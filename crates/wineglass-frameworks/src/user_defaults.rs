//! Scalar NSUserDefaults for Unity PlayerPrefs. Uses only Wineglass's protected
//! per-app Preferences directory. The standard domain starts with no values.
use super::{bundle_file_manager, FrameworkState};
use plist::{Dictionary, Value};
use std::collections::{BTreeMap, HashMap};
use std::io::{self, Cursor};
use std::path::{Path, PathBuf};
use wineglass_host::app_storage;
use wineglass_runtime::{
    stubs::{StubArgs, StubOutcome},
    GuestMemory,
};

const MAX_KEYS: usize = 4096;
const MAX_FILE: usize = 4 * 1024 * 1024;
const MAX_TEXT: usize = 256 * 1024;
const MAX_NUMBER_OBJECTS: usize = 8192;

#[derive(Clone, Debug)]
struct Domain {
    root: PathBuf,
    id: String,
    path: String,
    owner: u64,
    values: Dictionary,
    dirty: BTreeMap<String, Option<Value>>,
    good: bool,
    objects: HashMap<String, u64>,
}

#[derive(Clone, Copy, Debug)]
enum Number {
    Signed(i64),
    Unsigned(u64),
    Real(f64),
    Bool(bool),
}
impl Number {
    fn from(v: &Value) -> Option<Self> {
        match v {
            Value::Integer(i) => i
                .as_signed()
                .map(Self::Signed)
                .or_else(|| i.as_unsigned().map(Self::Unsigned)),
            Value::Real(x) => Some(Self::Real(*x)),
            Value::Boolean(x) => Some(Self::Bool(*x)),
            _ => None,
        }
    }
    fn value(self) -> Value {
        match self {
            Self::Signed(n) => Value::Integer(n.into()),
            Self::Unsigned(n) => Value::Integer(n.into()),
            Self::Real(n) => Value::Real(n),
            Self::Bool(n) => Value::Boolean(n),
        }
    }
    fn integer(self) -> i64 {
        match self {
            Self::Signed(n) => n,
            Self::Unsigned(n) => n as i64,
            Self::Real(n) => n as i64,
            Self::Bool(n) => i64::from(n),
        }
    }
    fn real(self) -> f64 {
        match self {
            Self::Signed(n) => n as f64,
            Self::Unsigned(n) => n as f64,
            Self::Real(n) => n,
            Self::Bool(n) => {
                if n {
                    1.0
                } else {
                    0.0
                }
            }
        }
    }
    fn encoding(self) -> &'static str {
        match self {
            Self::Signed(_) => "q",
            Self::Unsigned(_) => "Q",
            Self::Real(_) => "d",
            Self::Bool(_) => "c",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct Defaults {
    domain: Option<Domain>,
    numbers: HashMap<u64, Number>,
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn read_domain(root: &Path, path: &str) -> io::Result<Dictionary> {
    let v = match app_storage::read(root, path) {
        Ok(b) if b.len() <= MAX_FILE => {
            Value::from_reader(Cursor::new(b)).map_err(|_| invalid())?
        }
        Ok(_) => return Err(invalid()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Dictionary::new()),
        Err(e) => return Err(e),
    };
    match v {
        Value::Dictionary(d) if d.len() <= MAX_KEYS => Ok(d),
        _ => Err(invalid()),
    }
}

impl Domain {
    fn sync(&mut self) -> bool {
        if !self.good || self.path.is_empty() {
            return false;
        }
        if self.dirty.is_empty() {
            return true;
        }
        // Merge only our own pending keys. Keep other keys and plist types from
        // a pre-existing store; never overwrite unreadable or corrupt contents.
        let Ok(mut d) = read_domain(&self.root, &self.path) else {
            return false;
        };
        for (k, v) in &self.dirty {
            if let Some(value) = v {
                d.insert(k.to_owned(), value.clone());
            } else {
                d.remove(k);
            }
        }
        if d.len() > MAX_KEYS {
            return false;
        }
        let mut bytes = Vec::new();
        if Value::Dictionary(d.clone())
            .to_writer_binary(&mut bytes)
            .is_err()
            || bytes.len() > MAX_FILE
        {
            return false;
        }
        if app_storage::atomic_write(&self.root, &self.path, &bytes).is_err() {
            return false;
        }
        let prior = &self.values;
        self.objects.retain(|k, _| prior.get(k) == d.get(k));
        self.values = d;
        self.dirty.clear();
        true
    }

    fn set(&mut self, k: String, v: Option<Value>) {
        if !self.good || k.len() > 4096 || k.is_empty() {
            return;
        }
        if self.values.get(&k) == v.as_ref() {
            return;
        }
        if !self.values.contains_key(&k) && self.values.len() >= MAX_KEYS {
            return;
        }
        // Bound in-memory staging as well when the host refuses a write.
        let approx = |v: &Value| match v {
            Value::String(s) => s.len(),
            _ => 32,
        };
        let staged = self
            .dirty
            .iter()
            .filter(|(s, _)| s.as_str() != k.as_str())
            .try_fold(0usize, |n, (s, v)| {
                n.checked_add(s.len())?
                    .checked_add(v.as_ref().map_or(0, approx))
            });
        if staged
            .and_then(|n| {
                n.checked_add(k.len())?
                    .checked_add(v.as_ref().map_or(0, approx))
            })
            .is_none_or(|n| n > MAX_FILE)
        {
            return;
        }
        self.objects.remove(&k);
        if let Some(value) = &v {
            self.values.insert(k.clone(), value.clone());
        } else {
            self.values.remove(&k);
        }
        self.dirty.insert(k, v);
        self.sync(); // Immediate in-process visibility; failed disk commits can retry via synchronize.
    }
}

pub(super) fn standard(g: &mut FrameworkState) -> u64 {
    let Some(c) = &g.container else {
        return 0;
    };
    if let Some(d) = &g.user_defaults.domain {
        if d.root == c.root && d.id == c.id {
            return d.owner;
        }
    }
    if c.id.is_empty()
        || c.id.len() > 200
        || !c
            .id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return 0;
    }
    let path = format!("/home/Library/Preferences/{}.plist", c.id);
    let read = read_domain(&c.root, &path);
    let good = read.is_ok();
    let owner = g.objc.alloc_object("NSUserDefaults");
    g.user_defaults = Defaults {
        domain: Some(Domain {
            root: c.root.clone(),
            id: c.id.clone(),
            path,
            owner,
            values: read.unwrap_or_default(),
            dirty: Default::default(),
            objects: Default::default(),
            good,
        }),
        numbers: Default::default(),
    };
    owner
}

fn text<'a>(
    g: &'a FrameworkState,
    a: &StubArgs,
    m: &GuestMemory,
    obj: u64,
) -> Option<std::borrow::Cow<'a, str>> {
    bundle_file_manager::path_string(g, a, m, obj).filter(|s| s.len() <= MAX_TEXT)
}

fn replace(g: &mut FrameworkState, a: &StubArgs, m: &GuestMemory) -> u64 {
    let Some(s) = text(g, a, m, a.args[0]) else {
        return 0;
    };
    let Some(old) = text(g, a, m, a.args[2]) else {
        return 0;
    };
    let Some(new) = text(g, a, m, a.args[3]) else {
        return 0;
    };
    if old.is_empty() {
        return a.args[0];
    }
    let count = s.matches(old.as_ref()).count();
    if count == 0 {
        return a.args[0];
    }
    let Some(size) = s
        .len()
        .checked_sub(count * old.len())
        .and_then(|n| n.checked_add(count.checked_mul(new.len())?))
    else {
        return 0;
    };
    if size > MAX_TEXT {
        return 0;
    }
    let result = s.replace(old.as_ref(), new.as_ref());
    g.ns_string(result)
}

fn object(g: &mut FrameworkState, k: &str) -> u64 {
    let Some(d) = g.user_defaults.domain.as_ref() else {
        return 0;
    };
    if let Some(&o) = d.objects.get(k) {
        return o;
    }
    let Some(v) = d.values.get(k) else {
        return 0;
    };
    let o = if let Value::String(s) = v {
        if s.len() > MAX_TEXT {
            return 0;
        }
        let s = s.clone();
        g.ns_string(s)
    } else if let Some(n) = Number::from(v) {
        if g.user_defaults.numbers.len() >= MAX_NUMBER_OBJECTS {
            return 0;
        }
        let o = g.objc.alloc_object("NSNumber");
        g.user_defaults.numbers.insert(o, n);
        o
    } else {
        return 0;
    };
    g.user_defaults
        .domain
        .as_mut()
        .unwrap()
        .objects
        .insert(k.to_owned(), o);
    o
}

pub(super) fn message(
    g: &mut FrameworkState,
    recv: u64,
    sel: &str,
    a: &StubArgs,
    m: &mut GuestMemory,
) -> Option<StubOutcome> {
    use StubOutcome::{Return, ReturnFloat};
    if sel == "stringByReplacingOccurrencesOfString:withString:" && g.get_string(recv).is_some() {
        return Some(Return(replace(g, a, m)));
    }
    let d = g.user_defaults.domain.as_ref()?;
    let c = g.container.as_ref()?;
    if c.root != d.root || c.id != d.id {
        return None;
    }
    if let Some(&n) = g.user_defaults.numbers.get(&recv) {
        return Some(match sel {
            "objCType" => Return(g.c_strings.get(n.encoding(), m).unwrap_or(0)),
            "intValue" => Return(n.integer() as i32 as u32 as u64),
            "integerValue" | "longLongValue" => Return(n.integer() as u64),
            "floatValue" => ReturnFloat((n.real() as f32).to_bits() as u64),
            "doubleValue" => ReturnFloat(n.real().to_bits()),
            "boolValue" => Return((n.real() != 0.0) as u64),
            _ => return None,
        });
    }
    if recv != d.owner || recv == 0 {
        return None;
    }
    if sel == "dictionaryRepresentation" {
        // Never expose a partial snapshot or a placeholder for an unsupported value.
        if !d.good
            || !d
                .values
                .values()
                .all(|v| matches!(v, Value::String(_)) || Number::from(v).is_some())
        {
            return Some(Return(0));
        }
        let keys: Vec<_> = d.values.keys().cloned().collect();
        let mut pairs = Vec::with_capacity(keys.len());
        for k in keys {
            let o = object(g, &k);
            if o == 0 {
                return Some(Return(0));
            }
            pairs.push((g.ns_string(k), o));
        }
        let dict = g.objc.alloc_object("NSDictionary");
        g.dictionaries.insert(dict, pairs);
        return Some(Return(dict));
    }
    if sel == "synchronize" {
        return Some(Return(g.user_defaults.domain.as_mut()?.sync() as u64));
    }
    let (key_arg, kind) = match sel {
        "valueForKey:" | "objectForKey:" => (2, "get"),
        "stringForKey:" => (2, "get_string"),
        "integerForKey:" => (2, "get_int"),
        "boolForKey:" => (2, "get_bool"),
        "floatForKey:" => (2, "get_float"),
        "doubleForKey:" => (2, "get_double"),
        "setObject:forKey:" => (3, "obj"),
        "setInteger:forKey:" => (3, "int"),
        "setBool:forKey:" => (3, "bool"),
        // FP arguments use v0; key is the next integer register (x2).
        "setFloat:forKey:" => (2, "float"),
        "setDouble:forKey:" => (2, "double"),
        "removeObjectForKey:" => (2, "remove"),
        _ => return None,
    };
    let Some(key) = text(g, a, m, a.args[key_arg])
        .filter(|s| !s.is_empty() && s.len() <= 4096)
        .map(|s| s.into_owned())
    else {
        return Some(Return(0));
    };
    if kind == "get" {
        return Some(Return(object(g, &key)));
    }
    if kind == "get_string" {
        let value = g.user_defaults.domain.as_ref()?.values.get(&key);
        let text = match value {
            Some(Value::String(s)) if s.len() <= MAX_TEXT => Some(s.clone()),
            Some(Value::Integer(i)) => Some(i.to_string()),
            Some(Value::Real(v)) => Some(v.to_string()),
            Some(Value::Boolean(v)) => Some(if *v { "1" } else { "0" }.to_owned()),
            _ => None,
        };
        return Some(Return(text.map_or(0, |s| g.ns_string(s))));
    }
    if kind.starts_with("get_") {
        let n = g
            .user_defaults
            .domain
            .as_ref()?
            .values
            .get(&key)
            .and_then(Number::from);
        return Some(match kind {
            "get_int" => Return(n.map_or(0, |v| v.integer()) as u64),
            "get_bool" => Return(u64::from(n.is_some_and(|v| v.real() != 0.))),
            "get_float" => ReturnFloat((n.map_or(0., |v| v.real()) as f32).to_bits() as u64),
            _ => ReturnFloat(n.map_or(0., |v| v.real()).to_bits()),
        });
    }
    let v = match kind {
        "obj" if a.args[2] == 0 => None,
        "obj" => {
            if let Some(n) = g.user_defaults.numbers.get(&a.args[2]) {
                Some(n.value())
            } else if let Some(s) = text(g, a, m, a.args[2]) {
                Some(Value::String(s.into_owned()))
            } else {
                return Some(Return(0));
            }
        }
        "int" => Some(Value::Integer((a.args[2] as i64).into())),
        "bool" => Some(Value::Boolean(a.args[2] as u8 != 0)),
        "float" => Some(Value::Real(f32::from_bits(a.fp[0] as u32) as f64)),
        "double" => Some(Value::Real(f64::from_bits(a.fp[0]))),
        "remove" => None,
        _ => return None,
    };
    g.user_defaults.domain.as_mut()?.set(key, v);
    Some(Return(0))
}
