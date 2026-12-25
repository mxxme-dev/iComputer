//! Explicit opt-in JSON pipeline diagnostics. Never logs string contents.
use wineglass_runtime::GuestMemory;
use wineglass_runtime::Machine;
const CAP: usize = 16 * 1024 * 1024;
fn hash(data: impl IntoIterator<Item = u8>) -> u64 {
    data.into_iter().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
    })
}
fn managed(mem: &GuestMemory, ptr: u64, at: u64) {
    let Ok(len) = mem.read_u32(ptr.saturating_add(16)) else {
        return;
    };
    let len = len as usize;
    if len > CAP {
        return;
    }
    let Ok(raw) = mem.read_bytes(ptr.saturating_add(20), len * 2) else {
        eprintln!("[json-managed] pc={at:#x} ptr={ptr:#x} len={len} unreadable");
        return;
    };
    let first = raw.chunks_exact(2).position(|w| w == [0, 0]);
    let prefix = first.unwrap_or(len);
    let h = hash(raw.chunks_exact(2).take(prefix).map(|w| w[0]));
    eprintln!("[json-managed] pc={at:#x} ptr={ptr:#x} len={len} first_nul={first:?} ascii_prefix_hash={h:#x}");
}
fn sized(mem: &GuestMemory, ptr: u64, len: u64, at: u64) {
    if len > CAP as u64 {
        return;
    }
    let Ok(raw) = mem.read_bytes(ptr, len as usize) else {
        eprintln!("[json-copy] pc={at:#x} ptr={ptr:#x} len={len} unreadable");
        return;
    };
    let first = raw.iter().position(|&b| b == 0);
    let h = hash(raw[..first.unwrap_or(raw.len())].iter().copied());
    eprintln!(
        "[json-copy] pc={at:#x} ptr={ptr:#x} len={len} first_nul={first:?} prefix_hash={h:#x}"
    );
}
pub(super) fn install(machine: &mut Machine) {
    let Ok(spec) = std::env::var("WINEGLASS_TRACE_JSON_NATIVE_CALL") else {
        return;
    };
    let configs: Vec<_> = spec
        .split(',')
        .filter_map(|s| {
            let mut p = s.split(':');
            let pc = u64::from_str_radix(p.next()?.trim_start_matches("0x"), 16).ok()?;
            let register = p.next()?.parse::<usize>().ok()?;
            let mode = p.next().unwrap_or("json");
            if pc % 4 != 0 || register >= 31 {
                return None;
            }
            match mode {
                "json" => Some((pc, register, 0)),
                "managed" => Some((pc, register, 1)),
                "copy" => Some((pc, register, 2)),
                _ => None,
            }
        })
        .collect();
    if configs.is_empty() {
        return;
    }
    let (mut sites, mut previous) = match machine.native_calls.take() {
        Some((sites, handler)) => (sites, Some(handler)),
        None => (vec![], None),
    };
    let previous_sites = sites.clone();
    sites.extend(configs.iter().map(|c| c.0));
    let mut counts = vec![0; configs.len()];
    machine.native_calls = Some((
        sites,
        Box::new(move |at, cpu, mem| {
            for (i, &(pc, reg, mode)) in configs.iter().enumerate() {
                if at != pc || counts[i] >= 128 {
                    continue;
                }
                // Avoid exhausting the budget on numerous tiny conversions/copies.
                if mode == 1 && mem.read_u32(cpu.x[reg].saturating_add(16)).unwrap_or(0) < 100_000 {
                    continue;
                }
                if mode == 2 && cpu.x[2] < 100_000 {
                    continue;
                }
                counts[i] += 1;
                let ptr = cpu.x[reg];
                match mode {
                    1 => managed(mem, ptr, at),
                    2 => sized(mem, ptr, cpu.x[2], at),
                    _ => match mem.read_cstring(ptr, CAP) {
                        Ok(input) => {
                            let len = input.len();
                            let h = hash(input.bytes());
                            if len >= CAP {
                                eprintln!("[json-input] call {at:#x}: exceeded {} byte limit", CAP);
                            } else {
                                match serde_json::from_str::<serde_json::Value>(&input){
                                Ok(_)=>eprintln!("[json-input] call {at:#x}: ptr={ptr:#x} length={len} hash={h:#x} valid JSON"),
                                Err(e)=>eprintln!("[json-input] call {at:#x}: ptr={ptr:#x} length={len} hash={h:#x} invalid JSON category={:?} line={} column={}",e.classify(),e.line(),e.column()),
                            }
                            }
                        }
                        Err(_) => eprintln!("[json-input] call {at:#x}: unreadable input"),
                    },
                }
            }
            if previous_sites.contains(&at) {
                if let Some(handler) = &mut previous {
                    return handler(at, cpu, mem);
                }
            }
            false
        }),
    ));
}
