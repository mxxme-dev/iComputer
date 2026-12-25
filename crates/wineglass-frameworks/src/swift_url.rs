//! Minimal resilient Swift Foundation.URL bridge for guest-local file paths.
//! No guest path can be translated to a host path or trigger any network request.
//! Values hold stable handles into FrameworkState.urls, following existing pinned
//! NSObject storage semantics. Only the supported ABI operations are exposed.
use super::{stub_handler, FrameworkState, GuestMemory, StubOutcome, StubRegistry};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

const METADATA: &str = "$s10Foundation3URLVMa";
const BRIDGE_ARRAY: &str =
    "$sSa10FoundationE36_unconditionallyBridgeFromObjectiveCySayxGSo7NSArrayCSgFZ";
const BRIDGE_URL: &str =
    "$s10Foundation3URLV36_unconditionallyBridgeFromObjectiveCyACSo5NSURLCSgFZ";
const APPEND: &str = "$s10Foundation3URLV22appendingPathComponent_11isDirectoryACSS_SbtF";
const MAX_PATH: usize = 4096;

fn alloc_url(g: &mut FrameworkState, url: String) -> u64 {
    // Reuse pinned immutable handles for identical values.
    if let Some((&id, _)) = g
        .urls
        .iter()
        .find(|(_, value)| value.as_str() == url.as_str())
    {
        return id;
    }
    let id = g.objc.alloc_object("NSURL");
    g.urls.insert(id, url);
    id
}

fn escape(text: &str, keep_slash: bool) -> String {
    let mut result = String::new();
    const HEX: &[u8] = b"0123456789ABCDEF";
    for &byte in text.as_bytes() {
        if byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'.' | b'_' | b'~')
            || (keep_slash && byte == b'/')
        {
            result.push(byte as char);
        } else {
            result.push('%');
            result.push(HEX[(byte >> 4) as usize] as char);
            result.push(HEX[(byte & 15) as usize] as char);
        }
    }
    result
}

pub(super) fn directory_urls(g: &mut FrameworkState, directory: u64, domain: u64) -> u64 {
    let nodes = if domain & 1 != 0 && g.container.is_some() {
        match directory {
            5 => Some("/home/Library/"),
            9 => Some("/home/Documents/"),
            13 => Some("/home/Library/Caches/"),
            14 => Some("/home/Library/Application Support/"),
            _ => None,
        }
    } else {
        None
    };
    let objects = nodes
        .into_iter()
        .map(|p| alloc_url(g, format!("file://{}", escape(p, true))))
        .collect();
    let arr = g.objc.alloc_object("NSArray");
    g.arrays.insert(arr, objects);
    arr
}

// The iOS/arm64 Swift small-string representation and large immortal literals.
// Also accept Wineglass's existing (pointer,length) string bridge representation.
pub(super) fn string_pair(mem: &GuestMemory, first: u64, second: u64) -> Option<String> {
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&first.to_le_bytes());
    bytes[8..].copy_from_slice(&second.to_le_bytes());
    let tag = bytes[15];
    let string = if matches!(tag & 0xf0, 0xa0 | 0xe0 | 0xf0) {
        String::from_utf8(bytes[..(tag & 15) as usize].to_vec()).ok()?
    } else if matches!(first >> 60, 0x1 | 0xd) && second >> 60 == 8 {
        // Verified large immortal native UTF-8 literal: count in low 48 bits,
        // tagged object pointer points 32 bytes before the UTF-8 bytes.
        let len = usize::try_from(first & 0x0000_ffff_ffff_ffff).ok()?;
        if len > MAX_PATH {
            return None;
        }
        let p = (second & 0x0fff_ffff_ffff_ffff).checked_add(32)?;
        String::from_utf8(mem.read_bytes(p, len).ok()?).ok()?
    } else if second <= MAX_PATH as u64 {
        if second == 0 {
            String::new()
        } else {
            String::from_utf8(mem.read_bytes(first, second as usize).ok()?).ok()?
        }
    } else {
        return None;
    };
    (!string.contains('\0') && string.len() <= MAX_PATH).then_some(string)
}

fn append_file_component(base: &str, component: &str, is_directory: bool) -> Option<String> {
    // The supported virtual file URL path operations perform string-only URL
    // construction. Refuse traversal and platform-native separators.
    if !base.starts_with("file:///home/")
        || base.len() > MAX_PATH
        || component.is_empty()
        || component.starts_with('/')
        || component.contains(['\\', '\0'])
        || component
            .split('/')
            .any(|p| p.is_empty() || matches!(p, "." | ".."))
    {
        return None;
    }
    let mut value = format!("{}/{}", base.trim_end_matches('/'), escape(component, true));
    if is_directory {
        value.push('/');
    }
    (value.len() <= MAX_PATH).then_some(value)
}

// Resilient URL layout chosen by this bridge: one pinned non-null handle.
// ARM64 value witnesses copy that entire value and return destination; destroy
// clears the retired slot, not the immutable URL registry, so independent copies
// stay alive. Optional single payload uses the sole extra inhabitant (null).
fn value_metadata(mem: &mut GuestMemory) -> Option<u64> {
    let base = mem.allocate_scratch(4096)?;
    let meta = base + 0x100;
    let vwt = base + 0x200;
    let code = base + 0x300;
    // copy: ldr x8,[x1]; str x8,[x0]; ret
    // destroy: str xzr,[x0]; ret
    // getExtra: ldr x8,[x0]; cmp x8,#0; cset w0,eq; ret
    // storeExtra: cbz w1,ret; cmp w1,#1; b.ne trap; str xzr,[x0]; ret
    let words = [
        0xf9400028, 0xf9000008, 0xd65f03c0, 0xf900001f, 0xd65f03c0, 0xf9400008, 0xf100011f,
        0x1a9f17e0, 0xd65f03c0, 0x34000081, 0x7100043f, 0x54000061, 0xf900001f, 0xd65f03c0,
        0xd4200000,
    ];
    for (i, w) in words.into_iter().enumerate() {
        mem.write_u32(code + 4 * i as u64, w).ok()?;
    }
    mem.write_u64(meta - 8, vwt).ok()?;
    mem.write_u64(meta, 0x200).ok()?;
    // The type's reflection descriptor is unavailable; no fabricated descriptor.
    for off in [0, 0x10, 0x18, 0x20, 0x28] {
        mem.write_u64(vwt + off, code).ok()?;
    }
    for (off, value) in [
        (0x08, code + 12),
        (0x30, code + 20),
        (0x38, code + 36),
        (0x40, 8),
        (0x48, 8),
        (0x50, 0x0000000100010007),
    ] {
        mem.write_u64(vwt + off, value).ok()?;
    }
    Some(meta)
}

fn snapshot_urls(g: &FrameworkState, mem: &mut GuestMemory, arr: u64) -> Option<u64> {
    let urls = g.arrays.get(&arr)?;
    if urls.len() > 1024 || urls.iter().any(|id| !g.urls.contains_key(id)) {
        return None;
    }
    let count = urls.len() as u64;
    // Native array storage header (count +0x10, capacity/flags +0x18,
    // elements +0x20), exposed for read-only indexing. No generic class
    // metadata is invented: +0 is zero, pinned storage has immortal count.
    let storage = mem.allocate_scratch(32 + 8 * count)?;
    mem.write_u64(storage + 8, 0x80000004ffffffff).ok()?;
    mem.write_u64(storage + 16, count).ok()?;
    mem.write_u64(storage + 24, count << 1).ok()?;
    for (i, id) in urls.iter().enumerate() {
        mem.write_u64(storage + 32 + 8 * i as u64, *id).ok()?;
    }
    Some(storage)
}

fn fail(operation: &str) -> StubOutcome {
    eprintln!("[wineglass:swift] unsupported URL bridge operation: {operation}");
    StubOutcome::Exit(134)
}

pub(super) fn install(reg: &mut StubRegistry, state: Arc<Mutex<FrameworkState>>) {
    let metadata = Arc::new(Mutex::new(None::<u64>));
    let cached = metadata.clone();
    reg.register(
        METADATA,
        stub_handler(move |_, mem, _| {
            let mut cache = cached.lock().unwrap();
            if cache.is_none() {
                *cache = value_metadata(mem);
            }
            (*cache).map_or_else(
                || fail("metadata allocation"),
                |meta| StubOutcome::Return2(meta, 0),
            )
        }),
    );
    {
        let previous = reg.registered_handler(BRIDGE_ARRAY);
        let st = state.clone();
        let cached = metadata.clone();
        // Immutable snapshot cache keyed by element identity rather than NSArray
        // handle. Repeated equivalent directory queries reuse one guest allocation.
        let mut snapshots = HashMap::<Vec<u64>, u64>::new();
        reg.register(
            BRIDGE_ARRAY,
            stub_handler(move |a, mem, out| {
                if *cached.lock().unwrap() != Some(a.args[1]) || a.args[1] == 0 {
                    // Unrelated generic element types retain their previous behavior.
                    if let Some(prev) = &previous {
                        return (prev.lock().unwrap())(a, mem, out);
                    }
                    eprintln!("[wineglass:swift] unsupported NSArray bridge element metadata");
                    return StubOutcome::Return(0);
                }
                let g = st.lock().unwrap();
                let Some(elements) = g.arrays.get(&a.args[0]) else {
                    return fail("NSArray<URL> storage");
                };
                if let Some(&storage) = snapshots.get(elements) {
                    return StubOutcome::Return(storage);
                }
                if snapshots.len() >= 1024 {
                    return fail("NSArray<URL> snapshot capacity");
                }
                let Some(storage) = snapshot_urls(&g, mem, a.args[0]) else {
                    return fail("NSArray<URL> storage");
                };
                snapshots.insert(elements.clone(), storage);
                StubOutcome::Return(storage)
            }),
        );
    }
    {
        let st = state.clone();
        reg.register(
            BRIDGE_URL,
            stub_handler(move |a, mem, _| {
                let g = st.lock().unwrap();
                if !g.urls.contains_key(&a.args[0])
                    || mem.write_u64(a.all_regs[8], a.args[0]).is_err()
                {
                    return fail("NSURL bridge");
                }
                StubOutcome::Return(0)
            }),
        );
    }
    for (name, directory_flag) in [
        (APPEND, true),
        ("$s10Foundation3URLV22appendingPathComponentyACSSF", false),
    ] {
        let st = state.clone();
        reg.register(
            name,
            stub_handler(move |a, mem, _| {
                let mut g = st.lock().unwrap();
                let result = (|| {
                    let id = mem.read_u64(a.all_regs[20]).ok()?;
                    let base = g.urls.get(&id)?;
                    let component = string_pair(mem, a.args[0], a.args[1])?;
                    let raw =
                        append_file_component(base, &component, directory_flag && a.args[2] != 0)?;
                    let result = alloc_url(&mut g, raw);
                    mem.write_u64(a.all_regs[8], result).ok()
                })();
                result.map_or_else(
                    || fail("appendingPathComponent"),
                    |_| StubOutcome::Return(0),
                )
            }),
        );
    }
    let st = state.clone();
    reg.register(
        "$s10Foundation3URLV19_bridgeToObjectiveCSo5NSURLCyF",
        stub_handler(move |a, mem, _| {
            let g = st.lock().unwrap();
            mem.read_u64(a.all_regs[20])
                .ok()
                .filter(|id| g.urls.contains_key(id))
                .map_or_else(|| fail("URL to NSURL"), StubOutcome::Return)
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn metadata_and_array_layout() {
        let mut mem = GuestMemory::new();
        let meta = value_metadata(&mut mem).unwrap();
        let w = mem.read_u64(meta - 8).unwrap();
        assert_eq!(mem.read_u64(w + 0x40).unwrap(), 8);
        assert_eq!(mem.read_u64(w + 0x48).unwrap(), 8);
        let mut g = FrameworkState::new();
        let id = alloc_url(&mut g, "file:///home/Library/Application%20Support/".into());
        let arr = g.objc.alloc_object("NSArray");
        g.arrays.insert(arr, vec![id]);
        let storage = snapshot_urls(&g, &mut mem, arr).unwrap();
        assert_eq!(mem.read_u64(storage + 16).unwrap(), 1);
        assert_eq!(mem.read_u64(storage + 32).unwrap(), id);
        g.arrays.insert(arr, vec![123]);
        assert!(snapshot_urls(&g, &mut mem, arr).is_none());
    }
    #[test]
    fn verified_literal_and_component_join() {
        let mut mem = GuestMemory::new();
        mem.map_region(0x10000, 0x1000);
        mem.write_bytes(0x10020, b"google-heartbeat-storage")
            .unwrap();
        let s = string_pair(&mem, 0xd000000000000018, 0x8000000000010000).unwrap();
        assert_eq!(s, "google-heartbeat-storage");
        let base = "file:///home/Library/Application%20Support/";
        assert_eq!(
            append_file_component(base, &s, true).as_deref(),
            Some("file:///home/Library/Application%20Support/google-heartbeat-storage/")
        );
        assert_eq!(
            append_file_component(base, "a #.json", false).as_deref(),
            Some("file:///home/Library/Application%20Support/a%20%23.json")
        );
        for path in ["../escape", "/host", "a/../b", "a\\b", ""] {
            assert!(append_file_component(base, path, false).is_none());
        }
        assert!(append_file_component("https://example.com/", "a", false).is_none());
    }
    #[test]
    fn swift_url_metadata_bridge_and_append_use_correct_registers() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::new();
        install(&mut reg, state.clone());
        let mut mem = GuestMemory::new();
        mem.map_region(0x10000, 0x1000);
        let meta = match reg.dispatch(METADATA, [0; 8], 0, 0, 0, &mut mem) {
            Some(StubOutcome::Return2(v, 0)) => v,
            r => panic!("{r:?}"),
        };
        let (arr, url) = {
            let mut g = state.lock().unwrap();
            let u = alloc_url(&mut g, "file:///home/Library/Application%20Support/".into());
            let a = g.objc.alloc_object("NSArray");
            g.arrays.insert(a, vec![u]);
            (a, u)
        };
        let storage = match reg.dispatch(
            BRIDGE_ARRAY,
            [arr, meta, 0, 0, 0, 0, 0, 0],
            0,
            0,
            0,
            &mut mem,
        ) {
            Some(StubOutcome::Return(v)) => v,
            r => panic!("{r:?}"),
        };
        assert_eq!(mem.read_u64(storage + 32).unwrap(), url);
        mem.write_u64(0x10000, url).unwrap();
        let mut regs = [0; 31];
        regs[20] = 0x10000;
        regs[8] = 0x10008;
        let mut word = [0u8; 8];
        word[..3].copy_from_slice(b"abc");
        assert_eq!(
            reg.dispatch_fp(
                APPEND,
                [
                    u64::from_le_bytes(word),
                    0xe300000000000000,
                    1,
                    0,
                    0,
                    0,
                    0,
                    0
                ],
                [0; 8],
                0,
                0,
                0,
                regs,
                &mut mem
            ),
            Some(StubOutcome::Return(0))
        );
        let result = mem.read_u64(0x10008).unwrap();
        assert_eq!(
            state.lock().unwrap().urls[&result],
            "file:///home/Library/Application%20Support/abc/"
        );
    }
}
