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

#[derive(Clone, Debug, Default)]
pub(super) struct JsonState {
    nodes: usize,
    null: Option<u64>,
    nums: HashMap<u64, Value>,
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

fn object(g: &mut FrameworkState, v: Value) -> u64 {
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
        "intValue" => Return(i as i32 as u32 as u64),
        "unsignedIntValue" => Return(u as u32 as u64),
        "integerValue" | "longLongValue" => Return(i as u64),
        "unsignedIntegerValue" | "unsignedLongLongValue" => Return(u),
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

pub(super) fn message(
    g: &mut FrameworkState,
    r: u64,
    sel: &str,
    a: &StubArgs,
    m: &mut GuestMemory,
) -> Option<StubOutcome> {
    use StubOutcome::Return;
    if let Some(result) = local_collection_message(g, r, sel, a) {
        return Some(result);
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
        | "intValue"
        | "unsignedIntValue"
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

pub(super) fn class_message(
    g: &mut FrameworkState,
    cls: &str,
    sel: &str,
    a: &StubArgs,
) -> Option<StubOutcome> {
    use StubOutcome::Return;
    match (cls, sel) {
        ("NSMutableArray", "arrayWithCapacity:") => {
            if a.args[2] > MAX_COLLECTION as u64 {
                return Some(Return(0));
            }
            let r = g.objc.alloc_object("NSMutableArray");
            g.arrays.insert(r, Vec::new());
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
