//! Preserve actual property-list Foundation object types. A plist Boolean,
//! Integer, or Real is an NSNumber, not the decimal characters of a string.
//! Nested dictionaries and arrays retain their original ordering and types.
use super::{foundation_json, FrameworkState};
use plist::Value;
use serde_json::Value as NumberValue;

pub(super) fn object(g: &mut FrameworkState, v: &Value) -> u64 {
    match v {
        Value::Dictionary(d) => {
            let o = g.objc.alloc_object("NSDictionary");
            let pairs = d
                .iter()
                .map(|(k, v)| (g.ns_string(k.clone()), object(g, v)))
                .collect();
            g.dictionaries.insert(o, pairs);
            o
        }
        Value::Array(a) => {
            let o = g.objc.alloc_object("NSArray");
            let values = a.iter().map(|v| object(g, v)).collect();
            g.arrays.insert(o, values);
            o
        }
        Value::String(s) => g.ns_string(s.clone()),
        Value::Boolean(b) => foundation_json::object(g, NumberValue::Bool(*b)),
        Value::Integer(i) => {
            let n = i
                .as_signed()
                .map(NumberValue::from)
                .or_else(|| i.as_unsigned().map(NumberValue::from));
            n.map_or(0, |n| foundation_json::object(g, n))
        }
        Value::Real(x) => {
            // JSON's Number storage represents every finite IEEE-754 value.
            // Nonfinite NSNumber representations are currently unsupported;
            // do not silently make them null/zero or an NSString.
            serde_json::Number::from_f64(*x)
                .map_or(0, |n| foundation_json::object(g, NumberValue::Number(n)))
        }
        Value::Data(bytes) => {
            let o = g.objc.alloc_object("NSData");
            g.data_blobs.insert(o, bytes.clone());
            o
        }
        Value::Date(date) => {
            let t: std::time::SystemTime = (*date).into();
            let seconds = match t.duration_since(std::time::UNIX_EPOCH) {
                Ok(d) => d.as_secs_f64(),
                Err(e) => -e.duration().as_secs_f64(),
            };
            let o = g.objc.alloc_object("NSDate");
            g.dates.insert(o, seconds);
            o
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{install_framework_stubs, GuestMemory, StubOutcome, StubRegistry};
    use std::sync::{Arc, Mutex};
    #[test]
    fn typed_plist_nested_arrays_numbers_and_data() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        install_framework_stubs(&mut reg, state.clone());
        let mut m = GuestMemory::new();
        let data = vec![0, 1, 255];
        let date = std::time::UNIX_EPOCH - std::time::Duration::from_secs(3);
        let mut dict = plist::Dictionary::new();
        dict.insert(
            "items".into(),
            Value::Array(vec![
                Value::Boolean(false),
                Value::Boolean(true),
                Value::Integer((-42i64).into()),
                Value::Integer(u64::MAX.into()),
                Value::Real(2.5),
                Value::String("1".into()),
                Value::Data(data.clone()),
                Value::Date(date.into()),
            ]),
        );
        let (root, key) = {
            let mut g = state.lock().unwrap();
            (
                object(&mut g, &Value::Dictionary(dict)),
                g.ns_string("items".into()),
            )
        };
        let mut send = |receiver, selector: &str, arg| {
            let sel = state.lock().unwrap().objc.intern_selector(selector);
            reg.dispatch(
                "objc_msgSend",
                [receiver, sel, arg, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut m,
            )
            .unwrap()
        };
        let StubOutcome::Return(array) = send(root, "objectForKey:", key) else {
            panic!("dictionary")
        };
        assert_eq!(send(array, "count", 0), StubOutcome::Return(8));
        let ids = {
            let g = state.lock().unwrap();
            g.arrays[&array].clone()
        };
        {
            let g = state.lock().unwrap();
            for id in &ids[..5] {
                assert_eq!(g.objc.object_class(*id), Some("NSNumber"));
                assert!(g.get_string(*id).is_none());
            }
            assert_eq!(g.get_string(ids[5]), Some("1"));
            assert_eq!(g.data_blobs[&ids[6]], data);
            assert_eq!(g.dates[&ids[7]], -3.0);
        }
        assert_eq!(send(ids[0], "boolValue", 0), StubOutcome::Return(0));
        assert_eq!(send(ids[1], "boolValue", 0), StubOutcome::Return(1));
        assert_eq!(
            send(ids[2], "longLongValue", 0),
            StubOutcome::Return((-42i64) as u64)
        );
        assert_eq!(
            send(ids[3], "unsignedLongLongValue", 0),
            StubOutcome::Return(u64::MAX)
        );
        assert_eq!(
            send(ids[4], "doubleValue", 0),
            StubOutcome::ReturnFloat(2.5f64.to_bits())
        );
    }
}
