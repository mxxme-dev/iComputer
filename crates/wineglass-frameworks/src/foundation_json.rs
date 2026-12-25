//! Bounded local Foundation JSON reading. No service lookup, product creation,
//! network, or authorization behavior belongs in this adapter.
use super::{bundle_file_manager, FrameworkState};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use wineglass_runtime::{
    stubs::{StubArgs, StubOutcome},
    GuestMemory,
};

const MAX_INPUT: usize = 2 * 1024 * 1024;
const MAX_NODES: usize = 32 * 1024;
const MAX_SESSION: usize = 256 * 1024;
const MAX_COLLECTION: usize = 32 * 1024;

const MAX_NUMBER_FORMATTERS: usize = 4096;
const MAX_DECIMAL_TEXT: usize = 128;
const DECIMAL_STYLE: u64 = 1;

#[derive(Clone, Debug, Default)]
struct DecimalFormatter {
    style: u64,
    unsupported_locale: bool,
    unsupported_format: bool,
}

#[derive(Clone, Debug, Default)]
pub(super) struct JsonState {
    nodes: usize,
    null: Option<u64>,
    nums: HashMap<u64, Value>,
    number_formatters: HashMap<u64, DecimalFormatter>,
    dicts: HashSet<u64>,
    // Only sets of NSStrings have supported value-equality. Do not report a
    // partial count if a different value or an unsupported limit is encountered.
    sets: HashMap<u64, Option<HashSet<String>>>,
}

fn nodes(v: &Value, depth: u8, left: &mut usize) -> bool {
    if depth > 64 || *left == 0 {
        return false;
    }
    *left -= 1;
    match v {
        Value::Array(a) => a.len() <= *left && a.iter().all(|v| nodes(v, depth + 1, left)),
        Value::Object(d) => {
            if d.len() > *left {
                return false;
            }
            *left -= d.len();
            d.values().all(|v| nodes(v, depth + 1, left))
        }
        _ => true,
    }
}

pub(super) fn object(g: &mut FrameworkState, v: Value) -> u64 {
    match v {
        Value::Null => {
            if let Some(o) = g.foundation_json.null {
                o
            } else {
                let o = g.objc.alloc_object("NSNull");
                g.foundation_json.null = Some(o);
                o
            }
        }
        Value::String(s) => g.ns_string(s),
        Value::Array(a) => {
            let o = g.objc.alloc_object("NSArray");
            let v = a.into_iter().map(|v| object(g, v)).collect();
            g.arrays.insert(o, v);
            o
        }
        Value::Object(d) => {
            let o = g.objc.alloc_object("NSDictionary");
            let v = d
                .into_iter()
                .map(|(k, v)| (g.ns_string(k), object(g, v)))
                .collect();
            g.dictionaries.insert(o, v);
            g.foundation_json.dicts.insert(o);
            o
        }
        n @ (Value::Bool(_) | Value::Number(_)) => {
            let o = g.objc.alloc_object("NSNumber");
            g.foundation_json.nums.insert(o, n);
            o
        }
    }
}

/// Frozen 64-bit Swift.Int self is passed directly in x0 by the Swift ABI.
/// Bridge the exact signed value through the same NSNumber representation as +numberWithInteger:.
pub(super) fn install_swift_int_bridge(
    registry: &mut wineglass_runtime::StubRegistry,
    state: &std::sync::Arc<std::sync::Mutex<FrameworkState>>,
) {
    let st = state.clone();
    registry.register(
        "$sSi10FoundationE19_bridgeToObjectiveCSo8NSNumberCyF",
        wineglass_runtime::stubs::stub_handler(move |a, _, _| {
            let mut g = st.lock().unwrap();
            if g.foundation_json.nodes >= MAX_SESSION {
                return StubOutcome::Return(0);
            }
            g.foundation_json.nodes += 1;
            StubOutcome::Return(object(&mut g, Value::from(a.args[0] as i64)))
        }),
    );
}

fn fail(g: &mut FrameworkState, m: &mut GuestMemory, out: u64) -> u64 {
    if out != 0 && m.is_mapped(out, 8) && g.foundation_json.nodes < MAX_SESSION {
        let o = g.objc.alloc_object("NSError");
        g.errors
            .insert(o, (3840, "Invalid or unsupported JSON data".into()));
        g.foundation_json.nodes += 1;
        let _ = m.write_u64(out, o);
    }
    0
}

pub(super) fn read(g: &mut FrameworkState, a: &StubArgs, m: &mut GuestMemory) -> u64 {
    // The verified caller explicitly encodes its NSString as UTF-8 NSData,
    // requests immutable containers (options 0) and passes a nil NSError**.
    let [_, _, data, options, err, ..] = a.args;
    if options != 0 {
        return fail(g, m, err);
    }
    let Some(bytes) = g.data_blobs.get(&data).filter(|b| b.len() <= MAX_INPUT) else {
        return fail(g, m, err);
    };
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    let Ok(value) = serde_json::from_slice::<Value>(bytes) else {
        return fail(g, m, err);
    };
    // Without fragmentsAllowed, Foundation requires a top-level array or object.
    if !matches!(value, Value::Array(_) | Value::Object(_)) {
        return fail(g, m, err);
    }
    let mut left = MAX_NODES;
    if !nodes(&value, 0, &mut left) || MAX_NODES - left > MAX_SESSION - g.foundation_json.nodes {
        return fail(g, m, err);
    }
    g.foundation_json.nodes += MAX_NODES - left;
    object(g, value)
}

fn num(v: &Value, sel: &str, g: &mut FrameworkState, m: &mut GuestMemory) -> Option<StubOutcome> {
    use StubOutcome::{Return, ReturnFloat};
    let r = v
        .as_f64()
        .or_else(|| v.as_bool().map(|b| if b { 1. } else { 0. }))?;
    let i = v
        .as_i64()
        .unwrap_or_else(|| v.as_u64().map_or_else(|| r as i64, |u| u as i64));
    let u = v.as_u64().unwrap_or(i as u64);
    Some(match sel {
        "boolValue" => Return((r != 0.) as u64),
        "charValue" => Return(i as i8 as i32 as u32 as u64),
        "shortValue" => Return(i as i16 as i32 as u32 as u64),
        "intValue" => Return(i as i32 as u32 as u64),
        "unsignedCharValue" => Return(u as u8 as u64),
        "unsignedShortValue" => Return(u as u16 as u64),
        "unsignedIntValue" => Return(u as u32 as u64),
        "integerValue" | "longValue" | "longLongValue" => Return(i as u64),
        "unsignedIntegerValue" | "unsignedLongValue" | "unsignedLongLongValue" => Return(u),
        "floatValue" => ReturnFloat((r as f32).to_bits() as u64),
        "doubleValue" => ReturnFloat(r.to_bits()),
        "objCType" => {
            let s = if v.is_boolean() {
                "c"
            } else if v.is_i64() {
                "q"
            } else if v.is_u64() {
                "Q"
            } else {
                "d"
            };
            Return(g.c_strings.get(s, m).unwrap_or(0))
        }
        _ => return None,
    })
}

// Strict bounded subset of NSNumberFormatterDecimalStyle using the guest's
// existing C locale: ASCII digits, optional sign and a dot decimal separator,
// no grouping. The observed callers use plain mobile country/network code
// strings. Unknown locales, grouping and custom formats must not be guessed.
fn parse_guest_decimal(text: &str) -> Option<Value> {
    if text.is_empty() || text.len() > MAX_DECIMAL_TEXT || !text.is_ascii() {
        return None;
    }
    let body = text
        .strip_prefix('+')
        .or_else(|| text.strip_prefix('-'))
        .unwrap_or(text);
    let mut dot = false;
    let mut digits = 0;
    for byte in body.bytes() {
        match byte {
            b'0'..=b'9' => digits += 1,
            b'.' if !dot => dot = true,
            _ => return None,
        }
    }
    if digits == 0 {
        return None;
    }
    if dot {
        let n = text.parse::<f64>().ok()?;
        serde_json::Number::from_f64(n).map(Value::Number)
    } else if text.starts_with('-') {
        // Do not silently round a decimal integer beyond the model's signed
        // numeric range. Leading zeros still represent that actual integer.
        text.parse::<i64>().ok().map(Value::from)
    } else {
        text.parse::<u64>().ok().map(Value::from)
    }
}

fn number_formatter_message(
    g: &mut FrameworkState,
    r: u64,
    sel: &str,
    a: &StubArgs,
    m: &GuestMemory,
) -> Option<StubOutcome> {
    use StubOutcome::Return;
    if g.objc.object_class(r) != Some("NSNumberFormatter") {
        return None;
    }
    match sel {
        "init" => {
            if g.foundation_json.number_formatters.len() >= MAX_NUMBER_FORMATTERS {
                return Some(Return(0));
            }
            g.foundation_json
                .number_formatters
                .insert(r, DecimalFormatter::default());
            Some(Return(r))
        }
        "setNumberStyle:" => {
            if let Some(formatter) = g.foundation_json.number_formatters.get_mut(&r) {
                formatter.style = a.args[2];
            }
            Some(Return(0))
        }
        "numberStyle" => Some(Return(
            g.foundation_json
                .number_formatters
                .get(&r)
                .map_or(0, |f| f.style),
        )),
        "setLocale:" => {
            if let Some(formatter) = g.foundation_json.number_formatters.get_mut(&r) {
                // No Foundation NSLocale provider is installed yet. Use the
                // guest's default numeric locale only; an explicitly supplied
                // locale remains unsupported rather than being silently lost.
                formatter.unsupported_locale = a.args[2] != 0;
            }
            Some(Return(0))
        }
        "setDecimalSeparator:"
        | "setGroupingSeparator:"
        | "setUsesGroupingSeparator:"
        | "setPositivePrefix:"
        | "setNegativePrefix:"
        | "setPositiveSuffix:"
        | "setNegativeSuffix:"
        | "setMultiplier:"
        | "setLenient:"
        | "setAllowsFloats:"
        | "setGeneratesDecimalNumbers:"
        | "setFormatterBehavior:"
        | "setFormat:" => {
            if let Some(formatter) = g.foundation_json.number_formatters.get_mut(&r) {
                formatter.unsupported_format = true;
            }
            Some(Return(0))
        }
        "numberFromString:" => {
            let valid = g
                .foundation_json
                .number_formatters
                .get(&r)
                .is_some_and(|f| {
                    f.style == DECIMAL_STYLE && !f.unsupported_locale && !f.unsupported_format
                });
            if !valid || g.foundation_json.nodes >= MAX_SESSION {
                return Some(Return(0));
            }
            let Some(number) = bundle_file_manager::path_string(g, a, m, a.args[2])
                .and_then(|text| parse_guest_decimal(&text))
            else {
                return Some(Return(0));
            };
            g.foundation_json.nodes += 1;
            Some(Return(object(g, number)))
        }
        _ => None,
    }
}

pub(super) fn message(
    g: &mut FrameworkState,
    r: u64,
    sel: &str,
    a: &StubArgs,
    m: &mut GuestMemory,
) -> Option<StubOutcome> {
    use StubOutcome::Return;
    if let Some(result) = number_formatter_message(g, r, sel, a, m) {
        return Some(result);
    }
    if matches!(
        sel,
        "initWithFloat:" | "initWithDouble:" | "initWithLongLong:"
    ) && g.objc.object_class(r) == Some("NSNumber")
    {
        // ARM64 Objective-C Float/Double are in s0/d0, independent of
        // receiver/selector GPRs. Preserve finite values exactly in the
        // existing real NSNumber storage, not a coerced int.
        let value = if sel == "initWithLongLong:" {
            // Signed 64-bit Objective-C argument in x2; not a float.
            Some(Value::from(a.args[2] as i64))
        } else {
            floating_number(a, sel == "initWithDouble:")
        };
        let Some(value) = value else {
            return Some(Return(0));
        };
        if g.foundation_json.nodes >= MAX_SESSION || g.foundation_json.nums.contains_key(&r) {
            return Some(Return(0));
        }
        g.foundation_json.nums.insert(r, value);
        g.foundation_json.nodes += 1;
        return Some(Return(r));
    }
    if let Some(result) = local_collection_message(g, r, sel, a) {
        return Some(result);
    }
    if g.objc.object_class(r) == Some("NSMutableSet") && g.arrays.contains_key(&r) {
        let obj = a.args[2];
        let text = bundle_file_manager::path_string(g, a, m, obj).map(|s| s.into_owned());
        let index = g.arrays[&r].iter().position(|&id| {
            id == obj || text.as_deref().is_some_and(|s| g.get_string(id) == Some(s))
        });
        match sel {
            "addObject:" if obj != 0 => {
                if index.is_none() && g.arrays[&r].len() < MAX_COLLECTION {
                    let stored = text.map_or(obj, |s| g.ns_string(s));
                    g.arrays.get_mut(&r)?.push(stored);
                }
                return Some(Return(0));
            }
            "removeObject:" => {
                if let Some(i) = index {
                    g.arrays.get_mut(&r)?.remove(i);
                }
                return Some(Return(0));
            }
            "unionSet:" | "minusSet:" => {
                let other = g.arrays.get(&obj)?.clone();
                if sel == "minusSet:" {
                    g.arrays.get_mut(&r)?.retain(|item| !other.contains(item));
                } else {
                    let set = g.arrays.get_mut(&r)?;
                    for item in other {
                        if item != 0 && !set.contains(&item) && set.len() < MAX_COLLECTION {
                            set.push(item);
                        }
                    }
                }
                return Some(Return(0));
            }
            "removeAllObjects" => {
                g.arrays.get_mut(&r)?.clear();
                return Some(Return(0));
            }
            "count" => return Some(Return(g.arrays[&r].len() as u64)),
            "containsObject:" => return Some(Return(u64::from(index.is_some()))),
            "anyObject" => return Some(Return(g.arrays[&r].first().copied().unwrap_or(0))),
            "allObjects" => {
                let id = g.objc.alloc_object("NSArray");
                g.arrays.insert(id, g.arrays[&r].clone());
                return Some(Return(id));
            }
            _ => {}
        }
    }
    if g.objc.object_class(r) == Some("NSMutableDictionary") && g.dictionaries.contains_key(&r) {
        match sel {
            "setObject:forKey:" | "removeObjectForKey:" => {
                let key_arg = if sel == "setObject:forKey:" {
                    a.args[3]
                } else {
                    a.args[2]
                };
                let Some(key) = bundle_file_manager::path_string(g, a, m, key_arg)
                    .map(|s| s.into_owned())
                    .filter(|s| s.len() <= 4096)
                else {
                    return Some(Return(0));
                };
                let index = g.dictionaries[&r]
                    .iter()
                    .position(|(id, _)| g.get_string(*id) == Some(&key));
                if sel == "removeObjectForKey:" {
                    if let Some(i) = index {
                        g.dictionaries.get_mut(&r)?.remove(i);
                    }
                } else if a.args[2] != 0 {
                    if let Some(i) = index {
                        g.dictionaries.get_mut(&r)?[i].1 = a.args[2];
                    } else if g.dictionaries[&r].len() < MAX_COLLECTION {
                        let id = g.ns_string(key);
                        g.dictionaries.get_mut(&r)?.push((id, a.args[2]));
                    }
                }
                return Some(Return(0));
            }
            "removeAllObjects" => {
                g.dictionaries.get_mut(&r)?.clear();
                return Some(Return(0));
            }
            "count" => return Some(Return(g.dictionaries[&r].len() as u64)),
            _ => {}
        }
    }
    // Keep this path off every other message in the hot framework dispatcher.
    match sel {
        "objectForKey:" | "objectForKeyedSubscript:" if g.foundation_json.dicts.contains(&r) => {
            let k = bundle_file_manager::path_string(g, a, m, a.args[2]);
            return Some(Return(
                k.as_deref()
                    .and_then(|k| {
                        g.dictionaries
                            .get(&r)?
                            .iter()
                            .find(|(h, _)| g.get_string(*h) == Some(k))
                            .map(|(_, v)| *v)
                    })
                    .unwrap_or(0),
            ));
        }
        "addObject:" if g.objc.object_class(r) == Some("NSMutableArray") => {
            // The input and result are actual objects. Nil is never inserted.
            if a.args[2] == 0 {
                return None;
            }
            let items = g.arrays.entry(r).or_default();
            if items.len() >= MAX_COLLECTION {
                return None;
            }
            items.push(a.args[2]);
            return Some(Return(0));
        }
        "count" | "addObject:" | "removeObject:" | "removeAllObjects"
            if g.objc.object_class(r) == Some("NSMutableSet") =>
        {
            if sel == "removeAllObjects" {
                g.foundation_json.sets.remove(&r);
                return Some(Return(0));
            }
            if sel == "count" {
                return match g.foundation_json.sets.get(&r) {
                    None => Some(Return(0)),
                    Some(Some(s)) => Some(Return(s.len() as u64)),
                    Some(None) => None,
                };
            }
            let text = bundle_file_manager::path_string(g, a, m, a.args[2])
                .filter(|t| t.len() <= 4096)
                .map(|s| s.into_owned());
            let set = g
                .foundation_json
                .sets
                .entry(r)
                .or_insert_with(|| Some(HashSet::new()));
            let Some(text) = text else {
                *set = None;
                return None;
            };
            let s = set.as_mut()?;
            if sel == "removeObject:" {
                s.remove(&text);
            } else if s.len() < MAX_COLLECTION || s.contains(&text) {
                s.insert(text);
            } else {
                *set = None;
                return None;
            }
            return Some(Return(0));
        }
        "boolValue"
        | "charValue"
        | "shortValue"
        | "intValue"
        | "unsignedCharValue"
        | "unsignedShortValue"
        | "unsignedIntValue"
        | "longValue"
        | "unsignedLongValue"
        | "integerValue"
        | "longLongValue"
        | "unsignedIntegerValue"
        | "unsignedLongLongValue"
        | "floatValue"
        | "doubleValue"
        | "objCType" => {
            let value = g.foundation_json.nums.get(&r)?.clone();
            return num(&value, sel, g, m);
        }
        _ => (),
    }
    None
}

// Read only the value-equality string set bridge's actually stored keys.
pub(super) fn set_values(g: &FrameworkState, r: u64) -> Option<Vec<String>> {
    if g.objc.object_class(r) == Some("NSMutableSet") {
        if let Some(items) = g.arrays.get(&r) {
            let mut v = items
                .iter()
                .map(|&id| g.get_string(id).map(str::to_owned))
                .collect::<Option<Vec<_>>>()?;
            v.sort();
            return Some(v);
        }
    }

    match g.foundation_json.sets.get(&r) {
        Some(Some(values)) => {
            let mut out: Vec<_> = values.iter().cloned().collect();
            out.sort_unstable();
            Some(out)
        }
        None if g.objc.object_class(r) == Some("NSMutableSet") => Some(Vec::new()),
        _ => None,
    }
}

fn array_items(g: &FrameworkState, r: u64) -> Option<&[u64]> {
    g.arrays
        .get(&r)
        .map(Vec::as_slice)
        .or_else(|| (g.objc.object_class(r) == Some("NSMutableArray")).then_some(&[][..]))
}

fn dictionary_items(g: &FrameworkState, r: u64) -> Option<&[(u64, u64)]> {
    g.dictionaries
        .get(&r)
        .map(Vec::as_slice)
        .or_else(|| (g.objc.object_class(r) == Some("NSMutableDictionary")).then_some(&[][..]))
}

fn charge(left: &mut usize, amount: usize) -> Option<()> {
    *left = left.checked_sub(amount)?;
    Some(())
}

fn text_value(s: &str, bytes: &mut usize) -> Option<String> {
    // Conservatively budget six output bytes per UTF-8 byte (JSON escaping).
    charge(bytes, s.len().checked_mul(6)?.checked_add(2)?)?;
    Some(s.to_owned())
}

fn to_json(
    g: &FrameworkState,
    r: u64,
    depth: u8,
    nodes: &mut usize,
    bytes: &mut usize,
) -> Option<Value> {
    if depth > 64 || r == 0 {
        return None;
    }
    charge(nodes, 1)?;
    charge(bytes, 2)?;
    if let Some(text) = g.get_string(r) {
        return Some(Value::String(text_value(text, bytes)?));
    }
    if g.foundation_json.null == Some(r) || g.objc.object_class(r) == Some("NSNull") {
        return Some(Value::Null);
    }
    if let Some(n) = g.foundation_json.nums.get(&r) {
        charge(bytes, 32)?;
        return Some(n.clone());
    }
    if let Some(items) = array_items(g, r) {
        if items.len() > *nodes {
            return None;
        }
        let mut out = Vec::with_capacity(items.len());
        for &v in items {
            out.push(to_json(g, v, depth + 1, nodes, bytes)?);
        }
        return Some(Value::Array(out));
    }
    if let Some(items) = dictionary_items(g, r) {
        if items.len() > *nodes {
            return None;
        }
        let mut out = serde_json::Map::new();
        for &(key, val) in items {
            let k = text_value(g.get_string(key)?, bytes)?;
            out.insert(k, to_json(g, val, depth + 1, nodes, bytes)?);
        }
        return Some(Value::Object(out));
    }
    None
}

pub(super) fn write(g: &mut FrameworkState, a: &StubArgs, m: &mut GuestMemory) -> u64 {
    let [_, _, root, options, err, ..] = a.args;
    // Implement the compact, container-only serialization requested by
    // Foundation callers; unsupported options and invalid objects fail.
    if options != 0 {
        return fail(g, m, err);
    }
    let mut nodes_left = MAX_NODES;
    let mut bytes_left = MAX_INPUT;
    let Some(value) = to_json(g, root, 0, &mut nodes_left, &mut bytes_left) else {
        return fail(g, m, err);
    };
    if !matches!(value, Value::Array(_) | Value::Object(_)) {
        return fail(g, m, err);
    }
    let Ok(data) = serde_json::to_vec(&value) else {
        return fail(g, m, err);
    };
    if data.len() > MAX_INPUT || g.foundation_json.nodes >= MAX_SESSION {
        return fail(g, m, err);
    }
    let obj = g.objc.alloc_object("NSData");
    g.data_blobs.insert(obj, data);
    g.foundation_json.nodes += 1;
    obj
}

fn floating_number(a: &StubArgs, double: bool) -> Option<Value> {
    // JSON Number cannot store NaN or Infinity. Reject them explicitly,
    // never turn them into a null NSNumber or a numeric zero.
    let value = if double {
        f64::from_bits(a.fp[0])
    } else {
        f64::from(f32::from_bits(a.fp[0] as u32))
    };
    serde_json::Number::from_f64(value).map(Value::Number)
}

pub(super) fn class_message(
    g: &mut FrameworkState,
    cls: &str,
    sel: &str,
    a: &StubArgs,
    m: &GuestMemory,
) -> Option<StubOutcome> {
    use StubOutcome::Return;
    match (cls, sel) {
        ("NSNumber", "numberWithFloat:" | "numberWithDouble:") => {
            let Some(value) = floating_number(a, sel == "numberWithDouble:") else {
                return Some(Return(0));
            };
            if g.foundation_json.nodes >= MAX_SESSION {
                return Some(Return(0));
            }
            g.foundation_json.nodes += 1;
            Some(Return(object(g, value)))
        }
        (
            "NSNumber",
            "numberWithChar:"
            | "numberWithShort:"
            | "numberWithInt:"
            | "numberWithLong:"
            | "numberWithLongLong:"
            | "numberWithInteger:"
            | "numberWithUnsignedChar:"
            | "numberWithUnsignedShort:"
            | "numberWithUnsignedInt:"
            | "numberWithUnsignedLong:"
            | "numberWithUnsignedLongLong:"
            | "numberWithUnsignedInteger:"
            | "numberWithBool:",
        ) => {
            if g.foundation_json.nodes >= MAX_SESSION {
                return Some(Return(0));
            }
            // Darwin ARM64 int/short/char arguments occupy low bits; preserve
            // the signed width, not the unsigned value of a zero-extended W register.
            let v = a.args[2];
            let value = match sel {
                "numberWithChar:" => Value::from(v as i8),
                "numberWithShort:" => Value::from(v as i16),
                "numberWithInt:" => Value::from(v as i32),
                "numberWithLong:" | "numberWithLongLong:" | "numberWithInteger:" => {
                    Value::from(v as i64)
                }
                "numberWithUnsignedChar:" => Value::from(v as u8),
                "numberWithUnsignedShort:" => Value::from(v as u16),
                "numberWithUnsignedInt:" => Value::from(v as u32),
                "numberWithBool:" => Value::from(v as u8 != 0),
                _ => Value::from(v),
            };
            g.foundation_json.nodes += 1;
            Some(Return(object(g, value)))
        }
        ("NSDictionary" | "NSMutableDictionary", "dictionary" | "dictionaryWithCapacity:") => {
            if sel == "dictionaryWithCapacity:" && a.args[2] > MAX_COLLECTION as u64 {
                return Some(Return(0));
            }
            let id = g.objc.alloc_object(cls);
            g.dictionaries.insert(id, vec![]);
            g.foundation_json.dicts.insert(id);
            Some(Return(id))
        }
        ("NSDictionary" | "NSMutableDictionary", "dictionaryWithObjectsAndKeys:") => {
            // Darwin ARM64 variadic arguments are on the stack, after x2's
            // named first value. Walk complete pairs through the nil sentinel.
            let mut value = a.args[2];
            let mut pairs: Vec<(String, u64)> = Vec::new();
            for i in 0..=256u64 {
                if value == 0 {
                    let entries = pairs
                        .into_iter()
                        .map(|(key, value)| (g.ns_string(key), value))
                        .collect();
                    let id = g.objc.alloc_object(cls);
                    g.dictionaries.insert(id, entries);
                    g.foundation_json.dicts.insert(id);
                    return Some(Return(id));
                }
                let Some(at) = a.sp.checked_add(i * 16) else {
                    return Some(Return(0));
                };
                let (Ok(key), Ok(next)) = (m.read_u64(at), m.read_u64(at + 8)) else {
                    return Some(Return(0));
                };
                let Some(key) = bundle_file_manager::path_string(g, a, m, key)
                    .map(|s| s.into_owned())
                    .filter(|s| s.len() <= 4096)
                else {
                    return Some(Return(0));
                };
                if let Some(entry) = pairs.iter_mut().find(|e| e.0 == key) {
                    entry.1 = value;
                } else {
                    pairs.push((key, value))
                }
                value = next;
            }
            Some(Return(0))
        }
        ("NSArray" | "NSMutableArray", "array") | ("NSMutableArray", "arrayWithCapacity:") => {
            if sel == "arrayWithCapacity:" && a.args[2] > MAX_COLLECTION as u64 {
                return Some(Return(0));
            }
            let r = g.objc.alloc_object(cls);
            g.arrays.insert(r, Vec::new());
            Some(Return(r))
        }
        ("NSArray" | "NSMutableArray", "arrayWithArray:") => {
            let Some(values) = g.arrays.get(&a.args[2]) else {
                return Some(Return(0));
            };
            if values.len() > MAX_COLLECTION || values.contains(&0) {
                return Some(Return(0));
            }
            let values = values.clone();
            let r = g.objc.alloc_object(cls);
            g.arrays.insert(r, values);
            Some(Return(r))
        }
        ("NSDictionary" | "NSMutableDictionary", "dictionaryWithObjects:forKeys:") => {
            let Some(values) = array_items(g, a.args[2]) else {
                return Some(Return(0));
            };
            let Some(keys) = array_items(g, a.args[3]) else {
                return Some(Return(0));
            };
            if keys.len() != values.len()
                || keys.len() > MAX_COLLECTION
                || keys.iter().any(|&k| g.get_string(k).is_none())
                || values.contains(&0)
            {
                return Some(Return(0));
            }
            let entries = keys.iter().copied().zip(values.iter().copied()).collect();
            let r = g.objc.alloc_object(cls);
            g.dictionaries.insert(r, entries);
            g.foundation_json.dicts.insert(r);
            Some(Return(r))
        }
        _ => None,
    }
}

fn local_collection_message(
    g: &mut FrameworkState,
    r: u64,
    sel: &str,
    a: &StubArgs,
) -> Option<StubOutcome> {
    use StubOutcome::Return;
    match sel {
        "init" if matches!(g.objc.object_class(r), Some("NSArray" | "NSMutableArray")) => {
            g.arrays.entry(r).or_default();
            Some(Return(r))
        }
        "initWithCapacity:" if g.objc.object_class(r) == Some("NSMutableArray") => {
            if a.args[2] > MAX_COLLECTION as u64 {
                return Some(Return(0));
            }
            // Capacity is a hint, not a population count. Allocate backing
            // even before addObject:, but never insert placeholders.
            g.arrays.entry(r).or_default();
            Some(Return(r))
        }
        "init"
            if matches!(
                g.objc.object_class(r),
                Some("NSDictionary" | "NSMutableDictionary")
            ) =>
        {
            // A plain -init is the actual empty collection constructor, not
            // a bridge fallback. An allocated but uninitialized object still
            // has no dictionary backing until this selector is sent.
            g.dictionaries.entry(r).or_default();
            Some(Return(r))
        }
        "initWithDictionary:"
            if matches!(
                g.objc.object_class(r),
                Some("NSDictionary" | "NSMutableDictionary")
            ) =>
        {
            let source = a.args[2];
            if !matches!(
                g.objc.object_class(source),
                Some("NSDictionary" | "NSMutableDictionary")
            ) {
                return Some(Return(0));
            }
            // Require actual backing even when empty. An unknown allocation is
            // not an empty dictionary; never use the permissive helper here.
            let Some(entries) = g.dictionaries.get(&source) else {
                return Some(Return(0));
            };
            if entries.len() > MAX_COLLECTION
                || entries.iter().any(|&(key, value)| key == 0 || value == 0)
            {
                return Some(Return(0));
            }
            // Foundation's shallow collection copy preserves object identities
            // while changes to either dictionary's own backing stay independent.
            let json_string_keys = g.foundation_json.dicts.contains(&source)
                && entries.iter().all(|&(key, _)| g.get_string(key).is_some());
            let entries = entries.clone();
            g.dictionaries.insert(r, entries);
            if json_string_keys {
                g.foundation_json.dicts.insert(r);
            } else {
                g.foundation_json.dicts.remove(&r);
            }
            Some(Return(r))
        }
        "initWithArray:"
            if matches!(g.objc.object_class(r), Some("NSArray" | "NSMutableArray")) =>
        {
            let Some(values) = g.arrays.get(&a.args[2]) else {
                return Some(Return(0));
            };
            if values.len() > MAX_COLLECTION || values.contains(&0) {
                return Some(Return(0));
            }
            let values = values.clone();
            g.arrays.insert(r, values);
            Some(Return(r))
        }
        "removeAllObjects" if g.objc.object_class(r) == Some("NSMutableArray") => {
            g.arrays.entry(r).or_default().clear();
            Some(Return(0))
        }
        "initWithData:encoding:" if g.objc.object_class(r) == Some("NSString") => {
            let Some(data) = g
                .data_blobs
                .get(&a.args[2])
                .filter(|v| v.len() <= MAX_INPUT)
            else {
                return Some(Return(0));
            };
            let text = match a.args[3] {
                4 => std::str::from_utf8(data).ok().map(str::to_owned),
                1 if data.is_ascii() => std::str::from_utf8(data).ok().map(str::to_owned),
                5 => Some(data.iter().map(|&b| char::from(b)).collect()),
                _ => None,
            };
            let Some(text) = text else {
                return Some(Return(0));
            };
            g.strings.insert(r, text);
            Some(Return(r))
        }
        "valueForKey:" if array_items(g, r).is_some_and(|v| v.is_empty()) => {
            // NSArray KVC maps the requested key across its elements. With
            // zero elements this legitimately produces an empty array.
            let a = g.objc.alloc_object("NSArray");
            g.arrays.insert(a, Vec::new());
            Some(Return(a))
        }
        "addEntriesFromDictionary:" if g.objc.object_class(r) == Some("NSMutableDictionary") => {
            let src = dictionary_items(g, a.args[2])?.to_vec();
            if src.is_empty() {
                return Some(Return(0));
            }
            if src.len() > MAX_COLLECTION
                || src
                    .iter()
                    .any(|&(k, v)| g.get_string(k).is_none() || v == 0)
            {
                return None;
            }
            let mut out = dictionary_items(g, r)?.to_vec();
            for (key, val) in src {
                if let Some(pos) = out
                    .iter()
                    .position(|&(k, _)| g.get_string(k) == g.get_string(key))
                {
                    out[pos].1 = val;
                } else {
                    if out.len() >= MAX_COLLECTION {
                        return None;
                    }
                    out.push((key, val));
                }
            }
            g.dictionaries.insert(r, out);
            g.foundation_json.dicts.insert(r);
            Some(Return(0))
        }
        _ => None,
    }
}

#[cfg(test)]
mod array_lifecycle_tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use wineglass_runtime::StubRegistry;

    #[test]
    fn mutable_array_initializers_provide_real_empty_storage_and_sort_join() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        crate::install_framework_stubs(&mut reg, state.clone());
        let mut mem = GuestMemory::new();
        let (class, a, b, sep, compare) = {
            let mut s = state.lock().unwrap();
            (
                s.objc.class_handle("NSMutableArray").unwrap(),
                s.ns_string("zeta".into()),
                s.ns_string("alpha".into()),
                s.ns_string(" ".into()),
                s.objc.intern_selector("compare:"),
            )
        };
        let mut send = |receiver: u64, selector: &str, arg: u64| -> StubOutcome {
            let sel = state.lock().unwrap().objc.intern_selector(selector);
            reg.dispatch(
                "objc_msgSend",
                [receiver, sel, arg, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut mem,
            )
            .unwrap()
        };
        let value = |out| match out {
            StubOutcome::Return(v) => v,
            other => panic!("expected value: {other:?}"),
        };
        let array = value(send(class, "alloc", 0));
        assert_ne!(array, 0);
        assert_eq!(state.lock().unwrap().arrays.get(&array).unwrap().len(), 0);
        assert_eq!(value(send(array, "initWithCapacity:", 8)), array);
        assert_eq!(value(send(array, "count", 0)), 0);
        let empty = value(send(array, "componentsJoinedByString:", sep));
        assert_eq!(state.lock().unwrap().get_string(empty), Some(""));
        let _ = send(array, "addObject:", 0);
        assert!(state.lock().unwrap().arrays[&array].is_empty());
        assert_eq!(value(send(array, "addObject:", a)), 0);
        assert_eq!(value(send(array, "addObject:", b)), 0);
        assert_eq!(value(send(array, "init", 0)), array);
        assert_eq!(value(send(array, "count", 0)), 2);
        assert_eq!(value(send(array, "sortUsingSelector:", compare)), 0);
        let joined = value(send(array, "componentsJoinedByString:", sep));
        assert_eq!(state.lock().unwrap().get_string(joined), Some("alpha zeta"));
        let copy = value(send(class, "arrayWithArray:", array));
        let fresh = value(send(class, "array", 0));
        assert_eq!(value(send(fresh, "initWithArray:", array)), fresh);
        assert_eq!(value(send(array, "removeAllObjects", 0)), 0);
        assert_eq!(value(send(array, "count", 0)), 0);
        assert_eq!(value(send(copy, "count", 0)), 2);
        assert_eq!(value(send(fresh, "count", 0)), 2);
        assert_eq!(
            value(send(
                class,
                "arrayWithCapacity:",
                (MAX_COLLECTION as u64) + 1
            )),
            0
        );
        assert_eq!(value(send(class, "arrayWithCapacity:", 8)) > 0, true);
    }
}

#[cfg(test)]
mod swift_int_bridge_tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use wineglass_runtime::StubRegistry;

    #[test]
    fn swift_int_bridge_keeps_signed_64_bit_values() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        crate::install_framework_stubs(&mut reg, state.clone());
        let mut mem = GuestMemory::new();
        let symbol = "$sSi10FoundationE19_bridgeToObjectiveCSo8NSNumberCyF";
        for (i, n) in [i64::MIN, i64::MAX, -1, 0, 1, 0x1_0000_0001]
            .into_iter()
            .enumerate()
        {
            let name = if i % 2 == 0 {
                symbol.to_owned()
            } else {
                format!("_{symbol}")
            };
            let Some(StubOutcome::Return(obj)) = reg.dispatch(
                &name,
                [n as u64, 0xdead, 0, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut mem,
            ) else {
                panic!("integer bridge");
            };
            assert_ne!(obj, 0);
            let (selector, selector2) = {
                let mut g = state.lock().unwrap();
                assert_eq!(g.objc.object_class(obj), Some("NSNumber"));
                assert_eq!(g.foundation_json.nums[&obj].as_i64(), Some(n));
                (
                    g.objc.intern_selector("longLongValue"),
                    g.objc.intern_selector("integerValue"),
                )
            };
            for sel in [selector, selector2] {
                assert_eq!(
                    reg.dispatch(
                        "objc_msgSend",
                        [obj, sel, 0, 0, 0, 0, 0, 0],
                        0,
                        0,
                        0,
                        &mut mem
                    ),
                    Some(StubOutcome::Return(n as u64))
                );
            }
        }
        state.lock().unwrap().foundation_json.nodes = MAX_SESSION;
        assert_eq!(
            reg.dispatch(symbol, [0; 8], 0, 0, 0, &mut mem),
            Some(StubOutcome::Return(0))
        );
    }
}

#[cfg(test)]
mod float_box_tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use wineglass_runtime::StubRegistry;

    #[test]
    fn nsnumber_float_boxing_uses_s0_and_preserves_finite_value() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        crate::install_framework_stubs(&mut reg, state.clone());
        let mut mem = GuestMemory::new();
        let class = {
            let mut g = state.lock().unwrap();
            g.objc.register_class("NSNumber", Some("NSObject"), vec![])
        };
        let mut send = |receiver, name: &str, bits: u32| {
            let sel = state.lock().unwrap().objc.intern_selector(name);
            let mut fp = [0; 8];
            fp[0] = 0xfeed_beef_0000_0000 | u64::from(bits);
            fp[2] = 9f32.to_bits().into();
            reg.dispatch_fp(
                "objc_msgSend",
                [receiver, sel, 0xdead_beef, 0, 0, 0, 0, 0],
                fp,
                0,
                0,
                0,
                [0; 31],
                &mut mem,
            )
            .unwrap()
        };
        let ptr = |o| match o {
            StubOutcome::Return(v) => v,
            _ => panic!("expected object"),
        };
        for float in [1.25f32, -2.75, -0.0, f32::from_bits(1), f32::MAX] {
            let factory = ptr(send(class, "numberWithFloat:", float.to_bits()));
            let receiver = ptr(send(class, "alloc", 0));
            assert_ne!(factory, 0);
            assert_ne!(receiver, 0);
            assert_eq!(
                ptr(send(receiver, "initWithFloat:", float.to_bits())),
                receiver
            );
            for id in [factory, receiver] {
                assert_eq!(
                    send(id, "floatValue", 0),
                    StubOutcome::ReturnFloat(float.to_bits().into())
                );
                assert_eq!(
                    send(id, "doubleValue", 0),
                    StubOutcome::ReturnFloat(f64::from(float).to_bits())
                );
                assert_eq!(
                    send(id, "integerValue", 0),
                    StubOutcome::Return((float as i64) as u64)
                );
                assert_eq!(
                    send(id, "boolValue", 0),
                    StubOutcome::Return(u64::from(float != 0.))
                );
            }
        }
        let before = state.lock().unwrap().foundation_json.nodes;
        for float in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let receiver = ptr(send(class, "alloc", 0));
            assert_eq!(ptr(send(class, "numberWithFloat:", float.to_bits())), 0);
            assert_eq!(ptr(send(receiver, "initWithFloat:", float.to_bits())), 0);
            let g = state.lock().unwrap();
            assert!(!g.foundation_json.nums.contains_key(&receiver));
            assert_eq!(g.foundation_json.nodes, before);
        }
    }
}

#[cfg(test)]
mod double_box_tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use wineglass_runtime::StubRegistry;

    #[test]
    fn nsnumber_double_boxing_uses_d0_and_preserves_finite_value() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        crate::install_framework_stubs(&mut reg, state.clone());
        let mut mem = GuestMemory::new();
        let class = state
            .lock()
            .unwrap()
            .objc
            .register_class("NSNumber", Some("NSObject"), vec![]);
        let mut send = |receiver, name: &str, value: f64| {
            let sel = state.lock().unwrap().objc.intern_selector(name);
            let mut fp = [0; 8];
            fp[0] = value.to_bits();
            fp[2] = 9f64.to_bits();
            reg.dispatch_fp(
                "objc_msgSend",
                [receiver, sel, 0xdead_beef, 0, 0, 0, 0, 0],
                fp,
                0,
                0,
                0,
                [0; 31],
                &mut mem,
            )
            .unwrap()
        };
        let ptr = |o| match o {
            StubOutcome::Return(v) => v,
            _ => panic!("expected object"),
        };
        for value in [
            1.0000000000000002f64,
            -2.75,
            -0.0,
            f64::from_bits(1),
            f64::MAX,
        ] {
            let factory = ptr(send(class, "numberWithDouble:", value));
            let receiver = ptr(send(class, "alloc", 0.));
            assert_ne!(factory, 0);
            assert_ne!(receiver, 0);
            assert_eq!(ptr(send(receiver, "initWithDouble:", value)), receiver);
            for id in [factory, receiver] {
                assert_eq!(
                    send(id, "doubleValue", 0.),
                    StubOutcome::ReturnFloat(value.to_bits())
                );
                assert_eq!(
                    send(id, "floatValue", 0.),
                    StubOutcome::ReturnFloat((value as f32).to_bits().into())
                );
                assert_eq!(
                    send(id, "boolValue", 0.),
                    StubOutcome::Return(u64::from(value != 0.))
                );
            }
        }
        let before = state.lock().unwrap().foundation_json.nodes;
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let receiver = ptr(send(class, "alloc", 0.));
            assert_eq!(ptr(send(class, "numberWithDouble:", value)), 0);
            assert_eq!(ptr(send(receiver, "initWithDouble:", value)), 0);
            let g = state.lock().unwrap();
            assert!(!g.foundation_json.nums.contains_key(&receiver));
            assert_eq!(g.foundation_json.nodes, before);
        }
    }
}

#[cfg(test)]
mod long_long_box_tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use wineglass_runtime::StubRegistry;

    #[test]
    fn nsnumber_long_long_initializer_preserves_signed_x2_and_receiver() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        crate::install_framework_stubs(&mut reg, state.clone());
        let mut mem = GuestMemory::new();
        let class = state
            .lock()
            .unwrap()
            .objc
            .register_class("NSNumber", Some("NSObject"), vec![]);
        let mut send = |receiver, name: &str, value: i64| {
            let sel = state.lock().unwrap().objc.intern_selector(name);
            let mut fp = [0; 8];
            fp[0] = 9f64.to_bits();
            reg.dispatch_fp(
                "objc_msgSend",
                [receiver, sel, value as u64, 0, 0, 0, 0, 0],
                fp,
                0,
                0,
                0,
                [0; 31],
                &mut mem,
            )
            .unwrap()
        };
        let ptr = |o| match o {
            StubOutcome::Return(v) => v,
            _ => panic!("expected object"),
        };
        for value in [
            i64::MIN,
            i64::MAX,
            0,
            -1,
            9007199254740993,
            -9007199254740993,
        ] {
            let factory = ptr(send(class, "numberWithLongLong:", value));
            let receiver = ptr(send(class, "alloc", 0));
            assert_ne!(factory, 0);
            assert_ne!(receiver, 0);
            assert_eq!(ptr(send(receiver, "initWithLongLong:", value)), receiver);
            for id in [factory, receiver] {
                assert_eq!(
                    state.lock().unwrap().foundation_json.nums[&id].as_i64(),
                    Some(value)
                );
                assert_eq!(
                    send(id, "longLongValue", 0),
                    StubOutcome::Return(value as u64)
                );
                assert_eq!(
                    send(id, "integerValue", 0),
                    StubOutcome::Return(value as u64)
                );
                assert_eq!(
                    send(id, "boolValue", 0),
                    StubOutcome::Return(u64::from(value != 0))
                );
            }
            // Do not silently overwrite an initialized NSNumber.
            assert_eq!(ptr(send(receiver, "initWithLongLong:", 42)), 0);
            assert_eq!(
                send(receiver, "longLongValue", 0),
                StubOutcome::Return(value as u64)
            );
        }
        state.lock().unwrap().foundation_json.nodes = MAX_SESSION;
        let receiver = ptr(send(class, "alloc", 0));
        assert_eq!(ptr(send(receiver, "initWithLongLong:", 1)), 0);
        assert_eq!(ptr(send(class, "numberWithLongLong:", 1)), 0);
    }
}

#[cfg(test)]
mod dictionary_initializer_tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use wineglass_runtime::StubRegistry;

    #[test]
    fn copies_known_dictionary_entries_and_never_treats_unknown_as_empty() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        crate::install_framework_stubs(&mut reg, state.clone());
        let mut mem = GuestMemory::new();
        let (
            src,
            key,
            equivalent_key,
            first,
            second,
            third,
            empty,
            uninitialized,
            unknown,
            nontext,
            nontext_key,
            src_map,
        ) = {
            let mut g = state.lock().unwrap();
            let src = g.objc.alloc_object("NSMutableDictionary");
            let key = g.ns_string("fixture-key".into());
            let equivalent_key = g.ns_string("fixture-key".into());
            let first = object(&mut g, Value::from(42));
            let second = g.ns_string("source edited".into());
            let third = g.ns_string("copy edited".into());
            g.dictionaries.insert(src, vec![(key, first)]);
            g.foundation_json.dicts.insert(src);
            let empty = g.objc.alloc_object("NSDictionary");
            g.dictionaries.insert(empty, vec![]);
            let uninitialized = g.objc.alloc_object("NSMutableDictionary");
            let unknown = g.objc.alloc_object("NSDictionary");
            let nontext_key = object(&mut g, Value::from(7));
            let nontext = g.objc.alloc_object("NSDictionary");
            g.dictionaries.insert(nontext, vec![(nontext_key, first)]);
            let src_map = g.objc.alloc_object("NSMapTable");
            g.dictionaries.insert(src_map, vec![(key, first)]);
            (
                src,
                key,
                equivalent_key,
                first,
                second,
                third,
                empty,
                uninitialized,
                unknown,
                nontext,
                nontext_key,
                src_map,
            )
        };
        let (mutable_class, immutable_class) = {
            let g = state.lock().unwrap();
            (
                g.objc.class_handle("NSMutableDictionary").unwrap(),
                g.objc.class_handle("NSDictionary").unwrap(),
            )
        };
        let mut send = |receiver, name: &str, a: u64, b: u64| {
            let sel = state.lock().unwrap().objc.intern_selector(name);
            let Some(StubOutcome::Return(out)) = reg.dispatch(
                "objc_msgSend",
                [receiver, sel, a, b, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut mem,
            ) else {
                panic!("expected dictionary method return")
            };
            out
        };
        // LPMSegment and ISSegment use exactly +alloc / -init and keep
        // that object in their native ivar, not a factory-generated object.
        for class in [mutable_class, immutable_class] {
            let allocated = send(class, "alloc", 0, 0);
            assert!(!state.lock().unwrap().dictionaries.contains_key(&allocated));
            assert_eq!(send(allocated, "init", 0, 0), allocated);
            assert_eq!(state.lock().unwrap().dictionaries[&allocated].len(), 0);
            assert_eq!(send(allocated, "count", 0, 0), 0);
        }
        let copy = send(mutable_class, "alloc", 0, 0);
        assert_ne!(copy, src);
        assert_eq!(send(copy, "initWithDictionary:", src, 0), copy);
        assert_eq!(send(copy, "count", 0, 0), 1);
        assert_eq!(send(copy, "objectForKey:", equivalent_key, 0), first);
        // Both directions: shallow values remain shared, containers do not.
        send(src, "setObject:forKey:", second, key);
        assert_eq!(send(copy, "objectForKey:", key, 0), first);
        send(copy, "setObject:forKey:", third, key);
        assert_eq!(send(src, "objectForKey:", key, 0), second);
        let immutable = send(immutable_class, "alloc", 0, 0);
        assert_eq!(send(immutable, "initWithDictionary:", copy, 0), immutable);
        assert_eq!(send(immutable, "objectForKey:", key, 0), third);
        let empty_copy = send(mutable_class, "alloc", 0, 0);
        assert_eq!(
            send(empty_copy, "initWithDictionary:", empty, 0),
            empty_copy
        );
        assert_eq!(state.lock().unwrap().dictionaries[&empty_copy].len(), 0);
        // Unknown/other storage does not create an empty backing or alter an initialized destination.
        for invalid in [0, uninitialized, unknown, src_map, 0xdead_beef] {
            let fresh = state
                .lock()
                .unwrap()
                .objc
                .alloc_object("NSMutableDictionary");
            assert_eq!(send(fresh, "initWithDictionary:", invalid, 0), 0);
            assert!(!state.lock().unwrap().dictionaries.contains_key(&fresh));
            assert_eq!(send(copy, "initWithDictionary:", invalid, 0), 0);
            assert_eq!(send(copy, "objectForKey:", key, 0), third);
        }
        let other = send(immutable_class, "alloc", 0, 0);
        assert_eq!(send(other, "initWithDictionary:", nontext, 0), other);
        assert_eq!(send(other, "objectForKey:", nontext_key, 0), first);
    }
}

#[cfg(test)]
mod number_formatter_tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use wineglass_runtime::StubRegistry;

    #[test]
    fn decimal_formatter_uses_actual_strings_and_known_guest_locale_only() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        crate::install_framework_stubs(&mut reg, state.clone());
        let mut mem = GuestMemory::new();
        let (class, unknown, sample, fake_locale) = {
            let mut g = state.lock().unwrap();
            let cls = g
                .objc
                .register_class("NSNumberFormatter", Some("NSObject"), vec![]);
            let uninitialized = g.objc.alloc_object("NSNumberFormatter");
            let sample = g.ns_string("007".into());
            let fake_locale = g.objc.alloc_object("NSLocale");
            (cls, uninitialized, sample, fake_locale)
        };
        let mut send = |receiver, name: &str, a: u64| -> StubOutcome {
            let sel = state.lock().unwrap().objc.intern_selector(name);
            reg.dispatch(
                "objc_msgSend",
                [receiver, sel, a, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut mem,
            )
            .unwrap()
        };
        let p = |out| match out {
            StubOutcome::Return(v) => v,
            _ => panic!("expected number or object"),
        };
        assert_eq!(p(send(unknown, "numberFromString:", sample)), 0);
        let formatter = p(send(class, "alloc", 0));
        assert_ne!(formatter, 0);
        assert_eq!(p(send(formatter, "init", 0)), formatter);
        assert_eq!(p(send(formatter, "numberFromString:", sample)), 0);
        send(formatter, "setNumberStyle:", DECIMAL_STYLE);
        let obj = p(send(formatter, "numberFromString:", sample));
        assert_ne!(obj, 0);
        assert_eq!(p(send(obj, "integerValue", 0)), 7);
        for (text, expected) in [
            ("-42", -42.0),
            ("+12", 12.0),
            ("12.5", 12.5),
            ("-.5", -0.5),
            ("-0.0", -0.0),
        ] {
            let string = state.lock().unwrap().ns_string(text.into());
            let obj = p(send(formatter, "numberFromString:", string));
            assert_ne!(obj, 0);
            assert_eq!(
                send(obj, "doubleValue", 0),
                StubOutcome::ReturnFloat(f64::to_bits(expected))
            );
        }
        let before = state.lock().unwrap().foundation_json.nodes;
        for text in [
            "1,23",
            "1,234",
            "12abc",
            "12.3.4",
            "NaN",
            "Infinity",
            "1e3",
            "",
            ".",
            "+",
            " 12",
            "12 ",
            "１２",
            "18446744073709551616",
            "-9223372036854775809",
        ] {
            let id = state.lock().unwrap().ns_string(text.into());
            assert_eq!(p(send(formatter, "numberFromString:", id)), 0);
        }
        let long = state
            .lock()
            .unwrap()
            .ns_string("1".repeat(MAX_DECIMAL_TEXT + 1));
        assert_eq!(p(send(formatter, "numberFromString:", long)), 0);
        assert_eq!(p(send(formatter, "numberFromString:", 0)), 0);
        assert_eq!(state.lock().unwrap().foundation_json.nodes, before);
        send(formatter, "setNumberStyle:", 2);
        assert_eq!(p(send(formatter, "numberFromString:", sample)), 0);
        send(formatter, "setNumberStyle:", DECIMAL_STYLE);
        send(formatter, "setLocale:", fake_locale);
        assert_eq!(p(send(formatter, "numberFromString:", sample)), 0);
        send(formatter, "setLocale:", 0);
        send(formatter, "setGroupingSeparator:", sample);
        assert_eq!(p(send(formatter, "numberFromString:", sample)), 0);
    }
}

#[cfg(test)]
mod dictionary_plain_init_tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use wineglass_runtime::StubRegistry;

    #[test]
    fn plain_dictionary_init_establishes_actual_backing_only_for_initialized_receiver() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        crate::install_framework_stubs(&mut reg, state.clone());
        let mut mem = GuestMemory::new();
        let (immutable_class, mutable_class, key, equivalent, value) = {
            let mut g = state.lock().unwrap();
            (
                g.objc
                    .register_class("NSDictionary", Some("NSObject"), vec![]),
                g.objc
                    .register_class("NSMutableDictionary", Some("NSDictionary"), vec![]),
                g.ns_string("plain-init-key".into()),
                g.ns_string("plain-init-key".into()),
                g.ns_string("actual-value".into()),
            )
        };
        let mut send = |receiver, name: &str, a: u64, b: u64| {
            let sel = state.lock().unwrap().objc.intern_selector(name);
            let Some(StubOutcome::Return(out)) = reg.dispatch(
                "objc_msgSend",
                [receiver, sel, a, b, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut mem,
            ) else {
                panic!("expected dictionary method return")
            };
            out
        };
        let mutable = send(mutable_class, "alloc", 0, 0);
        let unknown = send(mutable_class, "alloc", 0, 0);
        assert_ne!(mutable, 0);
        assert_ne!(mutable, unknown);
        assert!(!state.lock().unwrap().dictionaries.contains_key(&mutable));
        assert!(!state.lock().unwrap().dictionaries.contains_key(&unknown));
        assert_eq!(send(mutable, "init", 0, 0), mutable);
        assert!(state.lock().unwrap().dictionaries[&mutable].is_empty());
        assert_eq!(send(mutable, "count", 0, 0), 0);
        assert_eq!(send(mutable, "objectForKey:", key, 0), 0);
        assert_eq!(send(mutable, "setObject:forKey:", value, key), 0);
        assert_eq!(send(mutable, "count", 0, 0), 1);
        assert_eq!(send(mutable, "objectForKey:", equivalent, 0), value);
        assert_eq!(send(mutable, "init", 0, 0), mutable);
        assert_eq!(send(mutable, "objectForKey:", key, 0), value);
        assert!(!state.lock().unwrap().dictionaries.contains_key(&unknown));
        let immutable = send(immutable_class, "alloc", 0, 0);
        assert_ne!(immutable, 0);
        assert!(!state.lock().unwrap().dictionaries.contains_key(&immutable));
        assert_eq!(send(immutable, "init", 0, 0), immutable);
        assert!(state.lock().unwrap().dictionaries[&immutable].is_empty());
        assert_eq!(send(immutable, "count", 0, 0), 0);
        assert_eq!(send(immutable, "objectForKey:", key, 0), 0);
        let copy = send(mutable_class, "alloc", 0, 0);
        assert_eq!(send(copy, "initWithDictionary:", unknown, 0), 0);
        assert!(!state.lock().unwrap().dictionaries.contains_key(&copy));
        assert_eq!(send(copy, "initWithDictionary:", immutable, 0), copy);
        assert!(state.lock().unwrap().dictionaries[&copy].is_empty());
    }
}
