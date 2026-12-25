//! Resilient os.Logger value and OSLog handle adapter. Swift's OSLog.swift
//! implementation stores one OSLog reference; the guest accesses it via
//! metadata, value witnesses and the logObject getter. No SDK reflection or
//! unsupported interpolation layout is invented.
use super::{stub_handler, swift_url, FrameworkState, GuestMemory, StubOutcome, StubRegistry};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use wineglass_runtime::stubs::StubArgs;
const ACCESSOR: &str = "$s2os6LoggerVMa";
const INIT: &str = "$s2os6LoggerV9subsystem8categoryACSS_SStcfC";
const DEFAULT_INIT: &str = "$s2os6LoggerVACycfC";
const GETTER: &str = "$s2os6LoggerV9logObjectSo03OS_a1_C0Cvg";
const OSLOG_INIT: &str = "$sSo9OS_os_logC0B0E9subsystem8categoryABSS_SStcfC";
const MAX_LOGS: usize = 256;
const MAX_NAME: usize = 4096;
#[derive(Clone, Debug, Eq, PartialEq)]
enum Identity {
    // Logger.init() wraps OSLog.default, not a named subsystem/category.
    Default,
    Named(String, String),
}
#[derive(Default)]
struct State {
    metadata: Option<u64>,
    // Stable backing handles, shared by wrappers referring to the same log.
    logs: HashMap<u64, Identity>,
}
fn rel(m: &mut GuestMemory, p: u64, t: u64) -> Option<()> {
    let d = i32::try_from(i128::from(t) - i128::from(p)).ok()?;
    m.write_u32(p, d as u32).ok()
}
fn ref_vwt(a: &StubArgs, m: &GuestMemory) -> Option<u64> {
    let mut candidates = a.addr_names.iter().filter_map(|(&p, n)| {
        (n.trim_start_matches('_') == "$sBOWV"
            && m.is_mapped(p, 88)
            && m.read_u64(p + 64).ok() == Some(8)
            && m.read_u64(p + 72).ok() == Some(8)
            && m.read_u32(p + 80).ok() == Some(0x10007)
            && m.read_u32(p + 84).ok() == Some(1)
            && (0..8).all(|i| {
                m.read_u64(p + 8 * i)
                    .ok()
                    .is_some_and(|x| x != 0 && m.is_mapped(x, 4))
            }))
        .then_some(p)
    });
    let p = candidates.next()?;
    candidates.next().is_none().then_some(p)
}
fn metadata(s: &mut State, a: &StubArgs, m: &mut GuestMemory) -> Option<u64> {
    if let Some(p) = s.metadata {
        return Some(p);
    }
    let w = ref_vwt(a, m)?;
    let base = m.allocate_scratch(4096)?;
    let meta = base + 0x100;
    let desc = base + 0x200;
    let module = base + 0x240;
    let module_name = base + 0x280;
    let type_name = base + 0x290;
    m.write_bytes(module_name, b"os\0").ok()?;
    m.write_bytes(type_name, b"Logger\0").ok()?;
    m.write_u32(module, 0).ok()?;
    rel(m, module + 8, module_name)?;
    m.write_u32(desc, 0x51).ok()?;
    rel(m, desc + 4, module)?;
    rel(m, desc + 8, type_name)?;
    // No SDK field reflection or external metadata pattern is claimed.
    m.write_u32(desc + 20, 1).ok()?;
    m.write_u32(desc + 24, 2).ok()?;
    m.write_u64(meta - 8, w).ok()?;
    m.write_u64(meta, 0x200).ok()?;
    m.write_u64(meta + 8, desc).ok()?;
    m.write_u64(meta + 16, 0).ok()?;
    s.metadata = Some(meta);
    Some(meta)
}
fn log_object(s: &mut State, g: &mut FrameworkState, identity: Identity) -> Option<u64> {
    if let Identity::Named(subsystem, category) = &identity {
        if subsystem.len() > MAX_NAME || category.len() > MAX_NAME {
            return None;
        }
    }
    if let Some((&id, _)) = s.logs.iter().find(|(_, log)| **log == identity) {
        return Some(id);
    }
    if s.logs.len() >= MAX_LOGS {
        return None;
    }
    let id = g.objc.alloc_object("OS_os_log");
    s.logs.insert(id, identity);
    Some(id)
}
fn swift_names(a: &StubArgs, m: &GuestMemory) -> Option<(String, String)> {
    // Reject nil pair: an empty Swift.String is the valid small-string tag.
    if (a.args[0] == 0 && a.args[1] == 0) || (a.args[2] == 0 && a.args[3] == 0) {
        return None;
    }
    Some((
        swift_url::string_pair(m, a.args[0], a.args[1])?,
        swift_url::string_pair(m, a.args[2], a.args[3])?,
    ))
}
fn fail(message: &str) -> StubOutcome {
    eprintln!("[Swift os.Logger] unsupported {message}");
    StubOutcome::Exit(134)
}
fn log_type(value: u64) -> bool {
    matches!(value, 0 | 1 | 2 | 0x10 | 0x11)
}
fn packed_message(m: &GuestMemory, fmt: u64, buffer: u64, size: u64) -> Option<String> {
    let format = m.read_cstring(fmt, MAX_NAME).ok()?;
    // Exact packed one-public-C-string encoding emitted by Swift os_log.
    // 0x02 preamble, one arg, descriptor 0x22 (public string), length 8.
    if size == 12 {
        let bytes = m.read_bytes(buffer, 12).ok()?;
        if bytes[..4] != [2, 1, 0x22, 8] {
            return None;
        }
        let pointer = u64::from_le_bytes(bytes[4..12].try_into().ok()?);
        let text = m.read_cstring(pointer, MAX_NAME).ok()?;
        if format.matches("%{public}s").count() == 1
            && format.replace("%{public}s", "").find('%').is_none()
        {
            return Some(format.replace("%{public}s", &text));
        }
    }
    None
}
pub(super) fn install(reg: &mut StubRegistry, framework: Arc<Mutex<FrameworkState>>) {
    let enabled = std::env::var("WINEGLASS_OS_LOG").ok().as_deref() == Some("1");
    install_policy(reg, framework, enabled);
}
fn install_policy(reg: &mut StubRegistry, framework: Arc<Mutex<FrameworkState>>, enabled: bool) {
    let s = Arc::new(Mutex::new(State::default()));
    let trace = std::env::var_os("WINEGLASS_TRACE_SWIFT_LOGGER").as_deref()
        == Some(std::ffi::OsStr::new("1"));
    {
        let s = s.clone();
        reg.register(
            ACCESSOR,
            stub_handler(move |a, m, _| {
                if !matches!(a.args[0] & 0xff, 0 | 0x3f | 0xff) || a.args[0] & !0x1ff != 0 {
                    return fail("metadata request");
                }
                metadata(&mut s.lock().unwrap(), a, m).map_or_else(
                    || fail("real OSLog reference witnesses"),
                    |p| StubOutcome::Return2(p, 0),
                )
            }),
        );
    }
    for (name, indirect) in [(INIT, true), (OSLOG_INIT, false)] {
        let s = s.clone();
        let g = framework.clone();
        reg.register(
            name,
            stub_handler(move |a, m, _| {
                let Some((sub, cat)) = swift_names(a, m) else {
                    return fail("Swift String names");
                };
                let Some(id) = log_object(
                    &mut s.lock().unwrap(),
                    &mut g.lock().unwrap(),
                    Identity::Named(sub, cat),
                ) else {
                    return fail("log object");
                };
                if indirect {
                    let dest = a.all_regs[8];
                    if dest == 0 || m.write_u64(dest, id).is_err() {
                        eprintln!(
                            "[Swift os.Logger] named init dest={dest:#x} mapped={} site={:#x}",
                            m.is_mapped(dest, 8),
                            a.call_site
                        );
                        return fail("Logger indirect result");
                    }
                    if trace {
                        eprintln!(
                            "[Swift os.Logger] named init site={:#x} dest={dest:#x} id={id:#x}",
                            a.call_site
                        );
                    }
                    StubOutcome::Return(0)
                } else {
                    if trace {
                        eprintln!(
                            "[Swift os.Logger] OSLog init site={:#x} id={id:#x}",
                            a.call_site
                        );
                    }
                    StubOutcome::Return(id)
                }
            }),
        );
    }
    {
        let s = s.clone();
        let g = framework.clone();
        reg.register(
            DEFAULT_INIT,
            stub_handler(move |a, m, _| {
                // The initializer of this resilient Swift struct returns through
                // x8. Its zero-argument overload takes no String pairs.
                let dest = a.all_regs[8];
                if dest == 0 || !m.is_mapped(dest, 8) {
                    eprintln!(
                        "[Swift os.Logger] default init dest={dest:#x} mapped={} site={:#x}",
                        m.is_mapped(dest, 8),
                        a.call_site
                    );
                    return fail("Logger default indirect result");
                }
                let Some(id) = log_object(
                    &mut s.lock().unwrap(),
                    &mut g.lock().unwrap(),
                    Identity::Default,
                ) else {
                    return fail("default log object");
                };
                if m.write_u64(dest, id).is_err() {
                    return fail("Logger default indirect result");
                }
                if trace {
                    eprintln!(
                        "[Swift os.Logger] default init site={:#x} dest={dest:#x} id={id:#x}",
                        a.call_site
                    );
                }
                StubOutcome::Return(0)
            }),
        );
    }
    {
        let s = s.clone();
        reg.register(
            GETTER,
            stub_handler(move |a, m, _| {
                // In the nonmutating resilient-value calling convention x20
                // contains the address of the stored Logger, not the OSLog ID.
                let receiver = a.all_regs[20];
                let id = m.read_u64(receiver).ok();
                let state = s.lock().unwrap();
                let valid = id.filter(|p| state.logs.contains_key(p));
                // No logging of subsystem/category strings or message payloads.
                // These are only getter-boundary guest addresses and handles.
                if trace || valid.is_none() {
                    eprintln!(
                        "[Swift os.Logger] getter site={:#x} receiver={receiver:#x} mapped={} id={id:#x?} valid={} x19={:#x} known_handles={}",
                        a.call_site,
                        m.is_mapped(receiver, 8),
                        valid.is_some(),
                        a.all_regs[19],
                        state.logs.len()
                    );
                }
                valid.map_or_else(|| fail("Logger self"), StubOutcome::Return)
            }),
        );
    }
    for (symbol, v) in [
        ("$sSo13os_log_type_ta0A0E5faultABvgZ", 0x11),
        ("$sSo13os_log_type_ta0A0E5errorABvgZ", 0x10),
        ("$sSo13os_log_type_ta0A0E5debugABvgZ", 2),
        ("$sSo13os_log_type_ta0A0E4infoABvgZ", 1),
        ("$sSo13os_log_type_ta0A0E7defaultABvgZ", 0),
    ] {
        reg.register(symbol, stub_handler(move |_, _, _| StubOutcome::Return(v)));
    }
    {
        let s = s.clone();
        let prev = reg.registered_handler("os_log_type_enabled");
        reg.register(
            "os_log_type_enabled",
            stub_handler(move |a, m, out| {
                if s.lock().unwrap().logs.contains_key(&a.args[0]) {
                    if !log_type(a.args[1]) {
                        return fail("log level");
                    }
                    return StubOutcome::Return(enabled as u64);
                }
                prev.as_ref().map_or_else(
                    || StubOutcome::Return(0),
                    |p| (p.lock().unwrap())(a, m, out),
                )
            }),
        );
    }
    for name in ["_os_log_impl", "_os_log_error_impl", "_os_log_fault_impl"] {
        let s = s.clone();
        let prev = reg.registered_handler(name);
        reg.register(
            name,
            stub_handler(move |a, m, out| {
                let log = s.lock().unwrap().logs.get(&a.args[1]).cloned();
                if let Some(identity) = log {
                    if !enabled {
                        return StubOutcome::Return(0);
                    }
                    let Some(message) = packed_message(m, a.args[3], a.args[4], a.args[5]) else {
                        return fail("packed log format");
                    };
                    match identity {
                        Identity::Default => {
                            eprintln!("[os_log default level={:#x}] {message}", a.args[2]);
                        }
                        Identity::Named(sub, cat) => {
                            eprintln!("[os_log {sub}/{cat} level={:#x}] {message}", a.args[2]);
                        }
                    }
                    return StubOutcome::Return(0);
                }
                prev.as_ref().map_or_else(
                    || StubOutcome::Return(0),
                    |p| (p.lock().unwrap())(a, m, out),
                )
            }),
        );
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn actual_logger_abi_metadata_ref_and_public_packed_message() {
        let g = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::with_builtins();
        install_policy(&mut reg, g.clone(), true);
        reg.set_resolved_imports(&[wineglass_runtime::ResolvedImport {
            name: "_$sBOWV".into(),
            library: None,
            stub_addr: 0x10100,
            known: true,
        }]);
        let mut m = GuestMemory::new();
        m.map_region(0x10000, 0x3000);
        for i in 0..8 {
            m.write_u64(0x10100 + 8 * i, 0x11000 + 4 * i).unwrap();
        }
        m.write_u64(0x10140, 8).unwrap();
        m.write_u64(0x10148, 8).unwrap();
        m.write_u32(0x10150, 0x10007).unwrap();
        m.write_u32(0x10154, 1).unwrap();
        let StubOutcome::Return2(meta, 0) =
            reg.dispatch(ACCESSOR, [0; 8], 0, 0, 0, &mut m).unwrap()
        else {
            panic!("metadata")
        };
        assert_eq!(m.read_u64(meta - 8).unwrap(), 0x10100);
        let (lo, hi) = crate::encode_swift_small_string("sub").unwrap();
        let (cl, ch) = crate::encode_swift_small_string("cat").unwrap();
        let mut regs = [0; 31];
        regs[8] = 0x11200;
        regs[20] = 0x11200;
        assert_eq!(
            reg.dispatch_fp(
                INIT,
                [lo, hi, cl, ch, 0, 0, 0, 0],
                [0; 8],
                0,
                0,
                0,
                regs,
                &mut m
            ),
            Some(StubOutcome::Return(0))
        );
        let id = m.read_u64(0x11200).unwrap();
        assert_eq!(g.lock().unwrap().objc.object_class(id), Some("OS_os_log"));
        assert_eq!(
            reg.dispatch_fp(GETTER, [0; 8], [0; 8], 0, 0, 0, regs, &mut m),
            Some(StubOutcome::Return(id))
        );
        // A separate native class has a two-word Swift object header followed
        // by the Logger field. The compiler adds the completed resilient field
        // offset into x8 for init, and into x20 for the getter.
        let objects = [0x11800, 0x11900];
        let field_offset = 16;
        let metadata_header = 0x11a00;
        for base in objects {
            m.write_u64(base, metadata_header).unwrap();
            m.write_u64(base + 8, 1).unwrap();
            let dest = base + field_offset;
            regs[8] = dest;
            // Supply unrelated registers to prove the zero-argument overload
            // never decodes the caller's scratch registers as Swift.Strings.
            assert_eq!(
                reg.dispatch_fp(DEFAULT_INIT, [u64::MAX; 8], [0; 8], 0, 0, 0, regs, &mut m),
                Some(StubOutcome::Return(0))
            );
        }
        let default_id = m.read_u64(objects[0] + field_offset).unwrap();
        assert_eq!(
            g.lock().unwrap().objc.object_class(default_id),
            Some("OS_os_log")
        );
        assert_ne!(default_id, id);
        assert_eq!(m.read_u64(objects[1] + field_offset).unwrap(), default_id);
        for base in objects {
            assert_eq!(m.read_u64(base).unwrap(), metadata_header);
            assert_eq!(m.read_u64(base + 8).unwrap(), 1);
        }
        for (addr, expected) in [
            (0x11200, id),
            (objects[0] + field_offset, default_id),
            (objects[1] + field_offset, default_id),
        ] {
            regs[20] = addr;
            assert_eq!(
                reg.dispatch_fp(GETTER, [0; 8], [0; 8], 0, 0, 0, regs, &mut m),
                Some(StubOutcome::Return(expected))
            );
        }
        // Neither the uninitialized field nor an arbitrary unmapped pointer
        // nor the handle itself may be mistaken for an indirect receiver.
        m.write_u64(0x11218, 0).unwrap();
        for addr in [0, 0x11218, objects[0], id, 0xffff_ff00] {
            regs[20] = addr;
            assert_eq!(
                reg.dispatch_fp(GETTER, [0; 8], [0; 8], 0, 0, 0, regs, &mut m),
                Some(StubOutcome::Exit(134))
            );
        }
        regs[8] = 0;
        assert_eq!(
            reg.dispatch_fp(DEFAULT_INIT, [0; 8], [0; 8], 0, 0, 0, regs, &mut m),
            Some(StubOutcome::Exit(134))
        );
        assert_eq!(
            reg.dispatch(
                "os_log_type_enabled",
                [default_id, 0, 0, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut m
            ),
            Some(StubOutcome::Return(1))
        );
        assert_eq!(
            reg.dispatch(
                "os_log_type_enabled",
                [id, 0x11, 0, 0, 0, 0, 0, 0],
                0,
                0,
                0,
                &mut m
            ),
            Some(StubOutcome::Return(1))
        );
        m.write_bytes(0x11300, b"context %{public}s\0").unwrap();
        m.write_bytes(0x11400, b"public text\0").unwrap();
        m.write_bytes(0x11500, &[2, 1, 0x22, 8]).unwrap();
        m.write_u64(0x11504, 0x11400).unwrap();
        assert_eq!(
            packed_message(&m, 0x11300, 0x11500, 12).as_deref(),
            Some("context public text")
        );
        assert_eq!(
            reg.dispatch(
                "_os_log_impl",
                [0, id, 0x11, 0x11300, 0x11500, 12, 0, 0],
                0,
                0,
                0,
                &mut m
            ),
            Some(StubOutcome::Return(0))
        );
    }
}
