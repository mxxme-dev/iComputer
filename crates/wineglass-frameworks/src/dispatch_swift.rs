//! Scoped Swift Dispatch resilient values and an actual guest-local serial queue.
//! No host queue or thread is invented. Idle synchronous private work executes
//! on its caller, as libdispatch permits; plain asynchronous work is delivered
//! by the runtime guest-worker FIFO. Unsupported ownership is explicit.
use super::{stub_handler, swift_url, FrameworkState, GuestMemory, StubOutcome, StubRegistry};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use wineglass_runtime::stubs::{
    GuestAsyncJob, GuestAsyncMailbox, GuestCallback, GuestCallbackResult, StubArgs, StubHandler,
};

const AUTORELEASE: &str = "$sSo17OS_dispatch_queueC8DispatchE20AutoreleaseFrequencyOMa";
const ATTRS: &str = "$sSo17OS_dispatch_queueC8DispatchE10AttributesVMa";
const FLAGS: &str = "$s8Dispatch0A13WorkItemFlagsVMa";
const FLAGS_DESC: &str = "$s8Dispatch0A13WorkItemFlagsVMn";
const FLAGS_CONF: &str = "$s8Dispatch0A13WorkItemFlagsVs10SetAlgebraAAMc";
const GLOBAL: &str = "$sSo17OS_dispatch_queueC8DispatchE6global3qosAbC0D3QoSV0G6SClassO_tFZ";
const ASYNC: &str = "$sSo17OS_dispatch_queueC8DispatchE5async5group3qos5flags7executeySo0a1_b1_F0CSg_AC0D3QoSVAC0D13WorkItemFlagsVyyXBtF";
const QOSCLASS: &str = "$s8Dispatch0A3QoSV0B6SClassOMa";
const QOS: &str = "$s8Dispatch0A3QoSVMa";
const ATTR_DESC: &str = "$sSo17OS_dispatch_queueC8DispatchE10AttributesVMn";
const ATTR_CONF: &str = "$sSo17OS_dispatch_queueC8DispatchE10AttributesVs10SetAlgebraACMc";
const ARRAY_CONF: &str = "$sSayxGSTsMc";
const EMPTY_SET: &str = "$ss10SetAlgebraPyxqd__ncSTRd__7ElementQyd__ACRtzlufCTj";
const QUEUE_INIT: &str = "$sSo17OS_dispatch_queueC8DispatchE5label3qos10attributes20autoreleaseFrequency6targetABSS_AC0D3QoSVAbCE10AttributesVAbCE011AutoreleaseI0OABSgtcfC";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Autorelease,
    Attributes,
    QosClass,
    Qos,
    AttributesArray,
    WorkItemFlags,
    WorkItemFlagsArray,
}
#[derive(Debug)]
struct Queue {
    label: String,
}
#[derive(Default)]
struct State {
    metas: HashMap<Kind, u64>,
    tokens: HashMap<Kind, u64>,
    queues: HashMap<u64, Queue>,
    globals: HashMap<u8, u64>, // canonical QoS tag -> immortal modeled global queue
}

// Darwin dispatch_get_global_queue accepts legacy priorities and QoS values.
// Swift's unspecified (tag5) and C priority0 both refer to the default queue.
fn c_global_tag(identifier: u64) -> Option<u8> {
    match identifier as i64 {
        -32768 | 0x09 => Some(0),
        -2 | 0x11 => Some(1),
        0 | 0x15 => Some(2),
        2 | 0x19 => Some(3),
        0x21 => Some(4),
        _ => None,
    }
}
fn global_queue(
    state: &Arc<Mutex<State>>,
    framework: &Arc<Mutex<FrameworkState>>,
    mailbox: &Arc<Mutex<GuestAsyncMailbox>>,
    tag: u8,
) -> Option<u64> {
    let tag = if tag == 5 { 2 } else { tag };
    let (label, priority) = match tag {
        0 => ("com.apple.root.background-qos", 4),
        1 => ("com.apple.root.utility-qos", 20),
        2 => ("com.apple.root.default-qos", 31),
        3 => ("com.apple.root.user-initiated-qos", 37),
        4 => ("com.apple.root.user-interactive-qos", 47),
        _ => return None,
    };
    let mut s = state.lock().unwrap();
    if let Some(&queue) = s.globals.get(&tag) {
        return Some(queue);
    }
    let queue = framework
        .lock()
        .unwrap()
        .objc
        .alloc_object("OS_dispatch_queue");
    if queue == 0 || !mailbox.lock().unwrap().register_concurrent(queue, priority) {
        return None;
    }
    s.queues.insert(
        queue,
        Queue {
            label: label.into(),
        },
    );
    s.globals.insert(tag, queue);
    Some(queue)
}
fn fail(operation: &str) -> StubOutcome {
    eprintln!("[wineglass:dispatch] unsupported Swift Dispatch operation: {operation}");
    StubOutcome::Exit(134)
}
fn forward(
    previous: &Option<StubHandler>,
    a: &StubArgs,
    mem: &mut GuestMemory,
    out: &mut Vec<u8>,
) -> StubOutcome {
    if let Some(handler) = previous {
        (handler.lock().unwrap())(a, mem, out)
    } else {
        fail(a.name)
    }
}
fn symbol<'a>(a: &'a StubArgs<'_>, ptr: u64) -> Option<&'a str> {
    a.addr_names
        .get(&ptr)
        .map(|name| name.strip_prefix('_').unwrap_or(name))
}

// Guest-resilient layouts chosen from the Swift public type definitions:
// enum tags 0..2/0..5 in a byte; Attributes.rawValue UInt64;
// WorkItemFlags.rawValue UInt (64-bit on this ARM64 guest); QoS = enum byte,
// padding and signed Int relativePriority. Real POD copy/destroy witnesses.
// The Array identity is restricted to the imported immortal empty singleton;
// general Array operations are unsupported and deliberately trap.
fn metadata(mem: &mut GuestMemory, kind: Kind) -> Option<u64> {
    let base = mem.allocate_scratch(4096)?;
    let meta = base + 0x100;
    let vwt = base + 0x200;
    let code = base + 0x300;
    let trap = code + 0x60;
    let destroy = code + 0x20;
    let get_tag = code + 0x28;
    let inject = code + 0x38;
    let (size, align, limit) = match kind {
        Kind::Autorelease => (1, 0, Some(2)),
        Kind::QosClass => (1, 0, Some(5)),
        Kind::Attributes
        | Kind::AttributesArray
        | Kind::WorkItemFlags
        | Kind::WorkItemFlagsArray => (8, 7, None),
        Kind::Qos => (16, 7, None),
    };
    let copy_words: &[u32] = match size {
        1 => &[0x39400028, 0x39000008, 0xd65f03c0],
        8 => &[0xf9400028, 0xf9000008, 0xd65f03c0],
        16 => &[0xf9400028, 0xf9400429, 0xf9000008, 0xf9000409, 0xd65f03c0],
        _ => return None,
    };
    for (i, &word) in copy_words.iter().enumerate() {
        mem.write_u32(code + 4 * i as u64, word).ok()?;
    }
    for (ptr, word) in [(destroy, 0xd65f03c0), (trap, 0xd4200000)] {
        mem.write_u32(ptr, word).ok()?;
    }
    if let Some(limit) = limit {
        // getEnumTag: ldrb w0,[x0]; ret. inject: cmp w1,#limit;
        // b.hi trap; strb w1,[x0]; ret; brk (invalid case).
        for (i, w) in [0x39400000, 0xd65f03c0].into_iter().enumerate() {
            mem.write_u32(get_tag + 4 * i as u64, w).ok()?;
        }
        for (i, w) in [
            0x7100003f | (limit << 10),
            0x54000068,
            0x39000001,
            0xd65f03c0,
            0xd4200000,
        ]
        .into_iter()
        .enumerate()
        {
            mem.write_u32(inject + 4 * i as u64, w).ok()?;
        }
    }
    mem.write_u64(meta - 8, vwt).ok()?;
    mem.write_u64(meta, if limit.is_some() { 0x201 } else { 0x200 })
        .ok()?;
    let array = matches!(kind, Kind::AttributesArray | Kind::WorkItemFlagsArray);
    for off in [0, 0x10, 0x18, 0x20, 0x28] {
        mem.write_u64(vwt + off, if array { trap } else { code })
            .ok()?;
    }
    mem.write_u64(vwt + 8, if array { trap } else { destroy })
        .ok()?;
    // Generic optional single-payload witnesses aren't used by this path;
    // fail explicitly if another operation tries to invoke them.
    mem.write_u64(vwt + 0x30, trap).ok()?;
    mem.write_u64(vwt + 0x38, trap).ok()?;
    mem.write_u64(vwt + 0x40, size).ok()?;
    mem.write_u64(vwt + 0x48, size).ok()?;
    mem.write_u64(
        vwt + 0x50,
        align
            | if limit.is_some() {
                0x200000
            } else if array {
                0x10000
            } else {
                0
            },
    )
    .ok()?;
    if limit.is_some() {
        for (off, val) in [(0x58, get_tag), (0x60, destroy), (0x68, inject)] {
            mem.write_u64(vwt + off, val).ok()?;
        }
    }
    Some(meta)
}
impl State {
    fn get_meta(&mut self, mem: &mut GuestMemory, kind: Kind) -> Option<u64> {
        if let Some(&v) = self.metas.get(&kind) {
            return Some(v);
        }
        let meta = metadata(mem, kind)?;
        self.metas.insert(kind, meta);
        Some(meta)
    }
    fn token(&mut self, mem: &mut GuestMemory, kind: Kind, descriptor: u64) -> Option<u64> {
        if let Some(&v) = self.tokens.get(&kind) {
            return Some(v);
        }
        let base = mem.allocate_scratch(4096)?;
        let trap = base + 0x200;
        // This is a restricted conformance identity used exclusively by the
        // native empty Attributes initializer; no protocol witness method is
        // implemented, and an accidental witness method call traps.
        mem.write_u32(trap, 0xd4200000).ok()?;
        mem.write_u64(base, descriptor).ok()?;
        for i in 1..64 {
            mem.write_u64(base + 8 * i, trap).ok()?;
        }
        self.tokens.insert(kind, base);
        Some(base)
    }
}

fn option_array_kind(a: &StubArgs, mem: &GuestMemory, addr: u64, len: u64) -> Option<Kind> {
    if len != 9 {
        return None;
    }
    let bytes = mem.read_bytes(addr, 9).ok()?;
    if &bytes[..4] != b"Say\x02" || bytes[8] != b'G' {
        return None;
    }
    let off = i32::from_le_bytes(bytes[4..8].try_into().ok()?) as i64;
    let descriptor = addr.checked_add(4)?.checked_add_signed(off)?;
    match symbol(a, mem.read_u64(descriptor).ok()?)? {
        ATTR_DESC => Some(Kind::AttributesArray),
        FLAGS_DESC => Some(Kind::WorkItemFlagsArray),
        _ => None,
    }
}

const BLOCK_NEEDS_FREE: u32 = 1 << 24;
const BLOCK_HAS_COPY_DISPOSE: u32 = 1 << 25;
const BLOCK_HAS_CTOR: u32 = 1 << 26;
const BLOCK_IS_GLOBAL: u32 = 1 << 28;
const BLOCK_IS_NOESCAPE: u32 = 1 << 23;
const MAX_BLOCK_BYTES: u64 = 64 * 1024;

// A global block is immortal. A stack block with no copy/dispose helpers and
// no constructors has trivially copyable captures: take a private owned guest
// copy before the caller can reuse its stack. Nontrivial ownership and already
// malloc-backed blocks need full Block retain/release semantics, so fail without
// scheduling them or pretending their captures were retained.
fn copy_async_block(
    a: &StubArgs,
    mem: &mut GuestMemory,
    queue: u64,
    block: u64,
    already_owned: bool,
) -> Result<GuestAsyncJob, &'static str> {
    if block == 0 || !mem.is_mapped(block, 32) {
        return Err("invalid asynchronous block header");
    }
    let isa = super::mask48(mem.read_u64(block).map_err(|_| "invalid block ISA")?);
    let kind = a
        .addr_names
        .get(&isa)
        .map(|name| name.trim_start_matches('_'))
        .ok_or("unknown block ISA")?;
    let flags = mem.read_u32(block + 8).map_err(|_| "invalid block flags")?;
    let entry = mem
        .read_u64(block + 16)
        .map_err(|_| "invalid block invoke")?;
    let descriptor = mem
        .read_u64(block + 24)
        .map_err(|_| "invalid block descriptor")?;
    let size = mem
        .read_u64(
            descriptor
                .checked_add(8)
                .ok_or("invalid block descriptor")?,
        )
        .map_err(|_| "invalid block size")?;
    if entry == 0
        || entry & 3 != 0
        || !mem.is_mapped(entry, 4)
        || !(32..=MAX_BLOCK_BYTES).contains(&size)
        || !mem.is_mapped(block, size)
    {
        return Err("invalid block invoke or size");
    }
    if kind == "NSConcreteGlobalBlock" && flags & BLOCK_IS_GLOBAL != 0 {
        return Ok(GuestAsyncJob {
            queue,
            entry,
            argument: block,
            scratch: None,
        });
    }
    // A copy produced by objc_property's Block arena already executed its
    // guest copy helper, preserving the captured references. Its record stays
    // pinned for the session, including after the caller's Block_release. Some
    // binaries import only concrete StackBlock/GlobalBlock, so a recognized
    // arena copy may retain its original StackBlock ISA; membership, NEEDS_FREE
    // and validated executable invoke are required, not the ISA alone.
    if already_owned {
        if !matches!(kind, "NSConcreteStackBlock" | "NSConcreteMallocBlock")
            || flags & BLOCK_NEEDS_FREE == 0
            || flags & (BLOCK_IS_GLOBAL | BLOCK_IS_NOESCAPE) != 0
            || !mem.is_image_executable(entry)
        {
            return Err("invalid previously owned asynchronous Block");
        }
        return Ok(GuestAsyncJob {
            queue,
            entry,
            argument: block,
            scratch: None,
        });
    }
    if kind != "NSConcreteStackBlock"
        || flags
            & (BLOCK_NEEDS_FREE
                | BLOCK_HAS_COPY_DISPOSE
                | BLOCK_HAS_CTOR
                | BLOCK_IS_GLOBAL
                | BLOCK_IS_NOESCAPE)
            != 0
    {
        return Err("nontrivial/private asynchronous block ownership unsupported");
    }
    let malloc_isa = a
        .addr_names
        .iter()
        .filter_map(|(&addr, name)| {
            (name.trim_start_matches('_') == "NSConcreteMallocBlock").then_some(addr)
        })
        .min()
        .ok_or("unresolved malloc Block class")?;
    let bytes = mem
        .read_contiguous_bytes(block, size as usize)
        .map_err(|_| "invalid block captures")?;
    let owned = mem
        .allocate_scratch(size)
        .ok_or("async block allocation failed")?;
    if mem.write_bytes(owned, &bytes).is_err()
        || mem.write_u64(owned, malloc_isa).is_err()
        || mem
            .write_u32(owned + 8, (flags & !0xffff) | BLOCK_NEEDS_FREE | 2)
            .is_err()
    {
        mem.release_scratch(owned);
        return Err("async block copy failed");
    }
    Ok(GuestAsyncJob {
        queue,
        entry,
        argument: owned,
        scratch: Some(owned),
    })
}

fn private_sync(
    mailbox: &Arc<Mutex<GuestAsyncMailbox>>,
    queue: u64,
    imp: u64,
    arg: u64,
    mem: &GuestMemory,
) -> StubOutcome {
    if imp == 0 || imp & 3 != 0 || !mem.is_mapped(imp, 4) {
        return fail("invalid private sync callback");
    }
    if !mailbox.lock().unwrap().begin_sync(queue) {
        return fail("busy/reentrant serial queue");
    }
    let mailbox = mailbox.clone();
    StubOutcome::GuestCallback(GuestCallback::new(
        imp,
        [arg, 0, 0, 0, 0, 0, 0, 0],
        move |_, _| {
            mailbox.lock().unwrap().end_sync(queue);
            GuestCallbackResult::Return(0)
        },
    ))
}

pub(super) fn install(reg: &mut StubRegistry, framework: &Arc<Mutex<FrameworkState>>) {
    let state = Arc::new(Mutex::new(State::default()));
    let mailbox = reg.guest_async_mailbox();
    for (name, kind) in [
        (AUTORELEASE, Kind::Autorelease),
        (ATTRS, Kind::Attributes),
        (FLAGS, Kind::WorkItemFlags),
        (QOSCLASS, Kind::QosClass),
        (QOS, Kind::Qos),
    ] {
        let state = state.clone();
        reg.register(
            name,
            stub_handler(move |_, mem, _| {
                state.lock().unwrap().get_meta(mem, kind).map_or_else(
                    || fail("metadata allocation"),
                    |meta| StubOutcome::Return2(meta, 0),
                )
            }),
        );
    }
    for (name, value) in [
        (
            "$sSo17OS_dispatch_queueC8DispatchE20AutoreleaseFrequencyO7inherityA2EmFWC",
            0,
        ),
        (
            "$sSo17OS_dispatch_queueC8DispatchE20AutoreleaseFrequencyO8workItemyA2EmFWC",
            1,
        ),
        (
            "$sSo17OS_dispatch_queueC8DispatchE20AutoreleaseFrequencyO5neveryA2EmFWC",
            2,
        ),
        ("$s8Dispatch0A3QoSV0B6SClassO10backgroundyA2EmFWC", 0),
        ("$s8Dispatch0A3QoSV0B6SClassO7utilityyA2EmFWC", 1),
        ("$s8Dispatch0A3QoSV0B6SClassO7defaultyA2EmFWC", 2),
        ("$s8Dispatch0A3QoSV0B6SClassO13userInitiatedyA2EmFWC", 3),
        ("$s8Dispatch0A3QoSV0B6SClassO15userInteractiveyA2EmFWC", 4),
        ("$s8Dispatch0A3QoSV0B6SClassO11unspecifiedyA2EmFWC", 5),
    ] {
        reg.register_data_word_u32(name, value);
    }
    for (name, tag) in [
        ("$s8Dispatch0A3QoSV10backgroundACvgZ", 0),
        ("$s8Dispatch0A3QoSV7utilityACvgZ", 1),
        ("$s8Dispatch0A3QoSV7defaultACvgZ", 2),
        ("$s8Dispatch0A3QoSV13userInitiatedACvgZ", 3),
        ("$s8Dispatch0A3QoSV15userInteractiveACvgZ", 4),
        ("$s8Dispatch0A3QoSV11unspecifiedACvgZ", 5),
    ] {
        reg.register(
            name,
            stub_handler(move |a, mem, _| {
                let mut bytes = [0u8; 16];
                bytes[0] = tag;
                let ptr = a.all_regs[8];
                if ptr == 0 || mem.write_bytes(ptr, &bytes).is_err() {
                    return fail("QoS indirect result");
                }
                StubOutcome::Return(0)
            }),
        );
    }
    reg.register(
        "$sSo17OS_dispatch_queueC8DispatchE10AttributesV10concurrentAEvgZ",
        stub_handler(|a, mem, _| {
            if a.all_regs[8] == 0 || mem.write_u64(a.all_regs[8], 2).is_err() {
                return fail("Attributes indirect result");
            }
            StubOutcome::Return(0)
        }),
    );
    // The generic Array metadata accessor is also used by the compiler's
    // lazy conformance cache. x0 is the metadata request, x1 the element
    // metadata, and the response is the same specialization plus state in
    // x1. Reuse the exact symbolic identity rather than creating a second
    // metadata instance or accepting unknown element types.
    {
        let previous = reg.registered_handler("$sSaMa");
        let state = state.clone();
        reg.register(
            "$sSaMa",
            stub_handler(move |a, mem, out| {
                let mut s = state.lock().unwrap();
                let array = [
                    (Kind::Attributes, Kind::AttributesArray),
                    (Kind::WorkItemFlags, Kind::WorkItemFlagsArray),
                ]
                .into_iter()
                .find_map(|(element, array)| {
                    (a.args[1] != 0 && s.metas.get(&element) == Some(&a.args[1])).then_some(array)
                });
                if let Some(array) = array {
                    // MetadataState values complete, nontransitively complete,
                    // layout complete, abstract; bit 8 is the nonblocking flag.
                    if (a.args[0] & !0x1ff) != 0
                        || !matches!(a.args[0] & 0xff, 0 | 0x3f | 0x7f | 0xff)
                    {
                        return fail("Dispatch generic Array metadata request");
                    }
                    return s.get_meta(mem, array).map_or_else(
                        || fail("Dispatch generic OptionSet array metadata"),
                        |meta| StubOutcome::Return2(meta, 0),
                    );
                }
                drop(s);
                forward(&previous, a, mem, out)
            }),
        );
    }
    // Global queues are process-owned canonical queue identities. Both the
    // C API and Swift's indirect resilient QoSClass argument reach the same
    // real cooperative worker scheduler and concurrent queue registration.
    for (name, swift) in [(GLOBAL, true), ("dispatch_get_global_queue", false)] {
        let state = state.clone();
        let framework = framework.clone();
        let mailbox = mailbox.clone();
        reg.register(
            name,
            stub_handler(move |a, mem, _| {
                let tag = if swift {
                    mem.read_u8(a.args[0]).ok().filter(|&v| v <= 5)
                } else if a.args[1] == 0 {
                    c_global_tag(a.args[0])
                } else {
                    None
                };
                let Some(tag) = tag else {
                    return if swift {
                        fail("invalid Swift global QoSClass")
                    } else {
                        StubOutcome::Return(0)
                    };
                };
                global_queue(&state, &framework, &mailbox, tag)
                    .map_or_else(|| fail("global queue allocation"), StubOutcome::Return)
            }),
        );
    }
    // Resolve only the exact symbolic Array of the two supported OptionSets,
    // whose imported descriptor is verified in the loader address/name table.
    for (name, shift) in [
        ("swift_getTypeByMangledNameInContext", 0usize),
        ("swift_getTypeByMangledNameInContextInMetadataState", 1usize),
    ] {
        let previous = reg.registered_handler(name);
        let state = state.clone();
        reg.register(
            name,
            stub_handler(move |a, mem, out| {
                if let Some(kind) = option_array_kind(a, mem, a.args[shift], a.args[shift + 1]) {
                    return state.lock().unwrap().get_meta(mem, kind).map_or_else(
                        || fail("Dispatch OptionSet array metadata"),
                        StubOutcome::Return,
                    );
                }
                forward(&previous, a, mem, out)
            }),
        );
    }
    {
        let previous = reg.registered_handler("swift_getWitnessTable");
        let state = state.clone();
        reg.register(
            "swift_getWitnessTable",
            stub_handler(move |a, mem, out| {
                let mut s = state.lock().unwrap();
                let kind = match symbol(a, a.args[0]) {
                    Some(ATTR_CONF) => Some(Kind::Attributes),
                    Some(FLAGS_CONF) => Some(Kind::WorkItemFlags),
                    Some(ARRAY_CONF) => [Kind::AttributesArray, Kind::WorkItemFlagsArray]
                        .into_iter()
                        .find(|k| s.metas.get(k) == Some(&a.args[1])),
                    _ => None,
                };
                if let Some(kind) = kind {
                    if s.metas.get(&kind) == Some(&a.args[1]) && a.args[1] != 0 {
                        return s
                            .token(mem, kind, a.args[0])
                            .map_or_else(|| fail("conformance token"), StubOutcome::Return);
                    }
                }
                drop(s);
                forward(&previous, a, mem, out)
            }),
        );
    }
    {
        let previous = reg.registered_handler(EMPTY_SET);
        let state = state.clone();
        reg.register(
            EMPTY_SET,
            stub_handler(move |a, mem, out| {
                let s = state.lock().unwrap();
                let Some((kind, array)) = [
                    (Kind::Attributes, Kind::AttributesArray),
                    (Kind::WorkItemFlags, Kind::WorkItemFlagsArray),
                ]
                .into_iter()
                .find(|(k, _)| a.args[3] != 0 && s.metas.get(k) == Some(&a.args[3])) else {
                    drop(s);
                    return forward(&previous, a, mem, out);
                };
                let valid = a.all_regs[20] == a.args[3]
                    && s.metas.get(&array) == Some(&a.args[1])
                    && s.tokens.get(&array) == Some(&a.args[2])
                    && s.tokens.get(&kind) == Some(&a.args[4])
                    && mem.read_u64(a.args[0]).ok().and_then(|p| symbol(a, p))
                        == Some("_swiftEmptyArrayStorage");
                if !valid || a.all_regs[8] == 0 || mem.write_u64(a.all_regs[8], 0).is_err() {
                    return fail("nonempty/invalid Dispatch OptionSet initializer");
                }
                StubOutcome::Return(0)
            }),
        );
    }
    {
        let state = state.clone();
        let framework = framework.clone();
        reg.register(
            QUEUE_INIT,
            stub_handler(move |a, mem, _| {
                let Some(label) = swift_url::string_pair(mem, a.args[0], a.args[1]) else {
                    return fail("queue label");
                };
                // Exactly the observed active serial default queue (no target,
                // unspecified QoS, empty Attributes, inherit autorelease policy).
                // Other scheduler configurations are not implemented yet.
                if mem.read_u8(a.args[2]).ok() != Some(5)
                    || mem.read_u64(a.args[2].checked_add(8).unwrap_or(0)).ok() != Some(0)
                    || mem.read_u64(a.args[3]).ok() != Some(0)
                    || mem.read_u8(a.args[4]).ok() != Some(0)
                    || a.args[5] != 0
                {
                    return fail("queue configuration");
                }
                let mut s = state.lock().unwrap();
                if s.queues.len() >= 256 {
                    return fail("private queue capacity");
                }
                let q = framework
                    .lock()
                    .unwrap()
                    .objc
                    .alloc_object("OS_dispatch_queue");
                if q == 0 {
                    return fail("queue allocation");
                }
                s.queues.insert(q, Queue { label });
                StubOutcome::Return(q)
            }),
        );
    }
    // Swift overlay's default async path is the actual dispatch_async fast
    // path: nil group, unspecified QoS, empty flags. The observed compiler
    // invokes Block_copy before passing its execute block, whose captured
    // closure has an independent reference in the existing pinned arena.
    // Feed the actual callback to the serial guest-worker FIFO; no invented
    // completion and no unsupported flags/QoS/group policy.
    {
        let state = state.clone();
        let framework = framework.clone();
        let mailbox = mailbox.clone();
        reg.register(
            ASYNC,
            stub_handler(move |a, mem, _| {
                let queue = a.all_regs[20];
                let main_identity = super::dispatch_main::queue_identity(&a.addr_names);
                let main = main_identity != 0 && queue == main_identity;
                if !main && !state.lock().unwrap().queues.contains_key(&queue) {
                    eprintln!("[wineglass:dispatch] Swift async invalid queue receiver={queue:#x} main_identity={main_identity:#x} site={:#x}",a.call_site);
                    return fail("Swift async unregistered queue");
                }
                if a.args[0] != 0
                    || mem.read_u8(a.args[1]).ok() != Some(5)
                    || mem.read_u64(a.args[1].checked_add(8).unwrap_or(0)).ok() != Some(0)
                    || mem.read_u64(a.args[2]).ok() != Some(0)
                {
                    return fail("Swift async unsupported group/QoS/flags");
                }
                let block = a.args[3];
                let owned = framework
                    .lock()
                    .unwrap()
                    .block_copies
                    .lock()
                    .unwrap()
                    .contains(&block);
                let global = mem
                    .read_u64(block)
                    .ok()
                    .map(super::mask48)
                    .and_then(|p| symbol(a, p))
                    .is_some_and(|s| s.trim_start_matches('_') == "NSConcreteGlobalBlock");
                if !owned && !global {
                    return fail("Swift async execute block not copied");
                }
                let work = match copy_async_block(a, mem, queue, block, owned) {
                    Ok(work) => work,
                    Err(reason) => return fail(reason),
                };
                if main {
                    // The Swift caller has already copied an arena-owned block,
                    // or supplied an immortal global block. Validate above then
                    // enqueue the exact stable object, not another memcpy or a
                    // worker job. CLI service_main_queue invokes target in x0.
                    if work.scratch.is_some() {
                        if let Some(ptr) = work.scratch { mem.release_scratch(ptr); }
                        return fail("Swift main async block not retained");
                    }
                    let mut g = framework.lock().unwrap();
                    if g.pending_main.len() >= 256 {
                        return fail("Swift main queue capacity");
                    }
                    g.pending_main.push_back((
                        std::time::Instant::now(),
                        super::ButtonAction { sender: 0, target: work.argument, selector: 0, imp: work.entry },
                        None,
                    ));
                    return StubOutcome::Return(0);
                }
                match mailbox.lock().unwrap().submit(work) {
                    Ok(()) => StubOutcome::Return(0),
                    Err(work) => {
                        if let Some(ptr) = work.scratch {
                            mem.release_scratch(ptr);
                        }
                        fail("Swift async private queue capacity/fault")
                    }
                }
            }),
        );
    }
    // Main queue handlers stay in place; only validated private serial queues
    // participate in this mailbox. After/deadline operations need timed queue
    // insertion, rather than pretending they are immediate dispatches.
    for (name, arg, is_f, delayed) in [
        ("dispatch_async", 0usize, false, false),
        ("dispatch_after", 1usize, false, true),
        ("dispatch_async_f", 0usize, true, false),
        ("dispatch_after_f", 1usize, true, true),
        ("dispatch_barrier_async", 0usize, false, false),
    ] {
        let previous = reg.registered_handler(name);
        let state = state.clone();
        let mailbox = mailbox.clone();
        let framework = framework.clone();
        reg.register(
            name,
            stub_handler(move |a, mem, out| {
                let queue = a.args[arg];
                let (known, global) = {
                    let s = state.lock().unwrap();
                    (
                        s.queues.contains_key(&queue),
                        s.globals.values().any(|&v| v == queue),
                    )
                };
                if known {
                    if delayed {
                        return fail("private delayed work not implemented");
                    }
                    let work = if is_f {
                        let entry = a.args[2];
                        if entry == 0 || entry & 3 != 0 || !mem.is_mapped(entry, 4) {
                            return fail("invalid private dispatch function");
                        }
                        GuestAsyncJob {
                            queue,
                            entry,
                            argument: a.args[1],
                            scratch: None,
                        }
                    } else {
                        let block = a.args[1];
                        let copies = framework.lock().unwrap().block_copies.clone();
                        let owned = copies.lock().unwrap().contains(&block);
                        match copy_async_block(a, mem, queue, block, owned) {
                            Ok(work) => work,
                            Err(reason) if global && !owned => {
                                // C dispatch_async is itself responsible for copying
                                // an ordinary stack Block with nontrivial captures.
                                // Use the existing real Block copy arena and execute
                                // its actual copy helper before publishing work.
                                let valid = mem
                                    .read_u64(block)
                                    .ok()
                                    .map(super::mask48)
                                    .and_then(|p| symbol(a, p))
                                    .is_some_and(|n| {
                                        n.trim_start_matches('_') == "NSConcreteStackBlock"
                                    })
                                    && mem.read_u32(block + 8).ok().is_some_and(|flags| {
                                        flags & BLOCK_HAS_COPY_DISPOSE != 0
                                            && flags
                                                & (BLOCK_NEEDS_FREE
                                                    | BLOCK_IS_GLOBAL
                                                    | BLOCK_IS_NOESCAPE
                                                    | BLOCK_HAS_CTOR)
                                                == 0
                                    })
                                    && mem
                                        .read_u64(block + 16)
                                        .ok()
                                        .is_some_and(|p| mem.is_image_executable(p))
                                    && mem.read_u64(block + 24).ok().is_some_and(|d| {
                                        mem.is_mapped(d, 32)
                                            && [16, 24].into_iter().all(|off| {
                                                mem.read_u64(d + off)
                                                    .ok()
                                                    .is_some_and(|p| mem.is_image_executable(p))
                                            })
                                    });
                                if !valid {
                                    return fail(reason);
                                }
                                let Ok(Some(copy)) = super::objc_property::copy_block(
                                    mem,
                                    &a.addr_names,
                                    &copies,
                                    block,
                                ) else {
                                    return fail("global dispatch Block copy");
                                };
                                let Ok(work) = copy_async_block(a, mem, queue, copy.object, true)
                                else {
                                    return fail("global dispatch copied Block invalid");
                                };
                                let Some(helper) = copy.helper else {
                                    return fail("global dispatch missing Block copy helper");
                                };
                                let mailbox = mailbox.clone();
                                let work = Mutex::new(Some(work));
                                return StubOutcome::GuestCallback(GuestCallback::new(
                                    helper,
                                    [copy.object, block, 0, 0, 0, 0, 0, 0],
                                    move |_, _| {
                                        let Some(work) = work.lock().unwrap().take() else {
                                            return GuestCallbackResult::Fail(
                                                "global dispatch Block submitted twice",
                                            );
                                        };
                                        if mailbox.lock().unwrap().submit(work).is_ok() {
                                            GuestCallbackResult::Return(0)
                                        } else {
                                            GuestCallbackResult::Fail(
                                                "global dispatch mailbox capacity/fault",
                                            )
                                        }
                                    },
                                ));
                            }
                            Err(reason) => return fail(reason),
                        }
                    };
                    return match mailbox.lock().unwrap().submit(work) {
                        Ok(()) => StubOutcome::Return(0),
                        Err(work) => {
                            if let Some(ptr) = work.scratch {
                                mem.release_scratch(ptr);
                            }
                            fail("private dispatch queue capacity/fault")
                        }
                    };
                }
                if let Some(handler) = &previous {
                    (handler.lock().unwrap())(a, mem, out)
                } else {
                    StubOutcome::Return(0)
                }
            }),
        );
    }
    for (name, is_f) in [("dispatch_sync", false), ("dispatch_sync_f", true)] {
        let previous = reg.registered_handler(name);
        let state = state.clone();
        let mailbox = mailbox.clone();
        reg.register(
            name,
            stub_handler(move |a, mem, out| {
                let queue = a.args[0];
                if !state.lock().unwrap().queues.contains_key(&queue) {
                    return if let Some(handler) = &previous {
                        (handler.lock().unwrap())(a, mem, out)
                    } else {
                        StubOutcome::Return(0)
                    };
                }
                let (imp, arg) = if is_f {
                    (a.args[2], a.args[1])
                } else {
                    (
                        a.args[1]
                            .checked_add(16)
                            .and_then(|p| mem.read_u64(p).ok())
                            .unwrap_or(0),
                        a.args[1],
                    )
                };
                private_sync(&mailbox, queue, imp, arg, mem)
            }),
        );
    }
    {
        let previous = reg.registered_handler("dispatch_queue_get_label");
        let state = state.clone();
        let framework = framework.clone();
        reg.register(
            "dispatch_queue_get_label",
            stub_handler(move |a, mem, out| {
                let label = state
                    .lock()
                    .unwrap()
                    .queues
                    .get(&a.args[0])
                    .map(|q| q.label.clone());
                if let Some(label) = label {
                    return StubOutcome::Return(
                        framework
                            .lock()
                            .unwrap()
                            .c_strings
                            .get(&label, mem)
                            .unwrap_or(0),
                    );
                }
                if let Some(handler) = &previous {
                    (handler.lock().unwrap())(a, mem, out)
                } else {
                    StubOutcome::Return(0)
                }
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wineglass_runtime::ResolvedImport;
    fn call(
        reg: &mut StubRegistry,
        mem: &mut GuestMemory,
        name: &str,
        args: [u64; 8],
        x8: u64,
        x20: u64,
    ) -> StubOutcome {
        let mut regs = [0; 31];
        regs[8] = x8;
        regs[20] = x20;
        reg.dispatch_fp(name, args, [0; 8], 0, 0, 0, regs, mem)
            .unwrap()
    }
    #[test]
    fn dispatch_swift_values_construct_real_default_serial_queue() {
        let g = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::new();
        install(&mut reg, &g);
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 0x1000);
        let pair = |o: StubOutcome| match o {
            StubOutcome::Return2(p, 0) => p,
            o => panic!("metadata {o:?}"),
        };
        let ret = |o: StubOutcome| match o {
            StubOutcome::Return(p) => p,
            o => panic!("return {o:?}"),
        };
        let af = pair(call(&mut reg, &mut m, AUTORELEASE, [0; 8], 0, 0));
        let at = pair(call(&mut reg, &mut m, ATTRS, [0; 8], 0, 0));
        let qos = pair(call(&mut reg, &mut m, QOS, [0; 8], 0, 0));
        for (meta, size) in [(af, 1), (at, 8), (qos, 16)] {
            let v = m.read_u64(meta - 8).unwrap();
            assert_eq!(m.read_u64(v + 0x40).unwrap(), size);
            assert_ne!(m.read_u64(v + 8).unwrap(), 0);
        }
        assert_eq!(
            reg.data_word_u32(
                "_$sSo17OS_dispatch_queueC8DispatchE20AutoreleaseFrequencyO7inherityA2EmFWC"
            ),
            Some(0)
        );
        assert_eq!(
            call(
                &mut reg,
                &mut m,
                "$s8Dispatch0A3QoSV11unspecifiedACvgZ",
                [0; 8],
                0x1100,
                0
            ),
            StubOutcome::Return(0)
        );
        assert_eq!(m.read_u8(0x1100).unwrap(), 5);
        reg.set_resolved_imports(&[
            ResolvedImport {
                name: format!("_{ATTR_DESC}"),
                library: None,
                stub_addr: 0x9000,
                known: true,
            },
            ResolvedImport {
                name: format!("_{ATTR_CONF}"),
                library: None,
                stub_addr: 0x9010,
                known: true,
            },
            ResolvedImport {
                name: format!("_{ARRAY_CONF}"),
                library: None,
                stub_addr: 0x9020,
                known: true,
            },
            ResolvedImport {
                name: "__swiftEmptyArrayStorage".into(),
                library: None,
                stub_addr: 0x9030,
                known: true,
            },
        ]);
        m.write_bytes(0x1200, b"Say\x02").unwrap();
        m.write_u32(0x1204, 0xfc).unwrap();
        m.write_bytes(0x1208, b"G").unwrap();
        m.write_u64(0x1300, 0x9000).unwrap();
        let array = ret(call(
            &mut reg,
            &mut m,
            "swift_getTypeByMangledNameInContext",
            [0x1200, 9, 0, 0, 0, 0, 0, 0],
            0,
            0,
        ));
        let aw = ret(call(
            &mut reg,
            &mut m,
            "swift_getWitnessTable",
            [0x9010, at, 0, 0, 0, 0, 0, 0],
            0,
            0,
        ));
        let sw = ret(call(
            &mut reg,
            &mut m,
            "swift_getWitnessTable",
            [0x9020, array, 0, 0, 0, 0, 0, 0],
            0,
            0,
        ));
        m.write_u64(0x1400, 0x9030).unwrap();
        m.write_u64(0x1500, u64::MAX).unwrap();
        assert_eq!(
            call(
                &mut reg,
                &mut m,
                EMPTY_SET,
                [0x1400, array, sw, at, aw, 0, 0, 0],
                0x1500,
                at
            ),
            StubOutcome::Return(0)
        );
        assert_eq!(m.read_u64(0x1500).unwrap(), 0);
        m.write_u64(0x1400, 0x9990).unwrap();
        assert_eq!(
            call(
                &mut reg,
                &mut m,
                EMPTY_SET,
                [0x1400, array, sw, at, aw, 0, 0, 0],
                0x1500,
                at
            ),
            StubOutcome::Exit(134)
        );
        m.write_bytes(0x1600, b"serial").unwrap();
        m.write_bytes(0x1700, &[0]).unwrap();
        m.write_u32(0x1800, 0xd65f03c0).unwrap();
        let args = [0x1600, 6, 0x1100, 0x1500, 0x1700, 0, 0, 0];
        let q = ret(call(&mut reg, &mut m, QUEUE_INIT, args, 0, 0));
        let q2 = ret(call(&mut reg, &mut m, QUEUE_INIT, args, 0, 0));
        assert_ne!(q, q2);
        assert_eq!(
            g.lock().unwrap().objc.object_class(q),
            Some("OS_dispatch_queue")
        );
        let label = ret(call(
            &mut reg,
            &mut m,
            "dispatch_queue_get_label",
            [q, 0, 0, 0, 0, 0, 0, 0],
            0,
            0,
        ));
        assert_eq!(m.read_cstring(label, 32).unwrap(), "serial");
        assert_eq!(
            call(
                &mut reg,
                &mut m,
                "dispatch_async",
                [q, 0, 0, 0, 0, 0, 0, 0],
                0,
                0
            ),
            StubOutcome::Exit(134)
        );
        assert!(matches!(
            call(
                &mut reg,
                &mut m,
                "dispatch_sync_f",
                [q, 0x1234, 0x1800, 0, 0, 0, 0, 0],
                0,
                0
            ),
            StubOutcome::GuestCallback(_)
        ));
        assert_eq!(
            call(
                &mut reg,
                &mut m,
                "dispatch_sync_f",
                [q, 0x1234, 0x1800, 0, 0, 0, 0, 0],
                0,
                0
            ),
            StubOutcome::Exit(134)
        );
    }

    #[test]
    fn work_item_flags_empty_initializer_and_owned_swift_async_execute_once() {
        use wineglass_runtime::{CpuState, Machine};
        let g = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::new();
        crate::objc_property::install(&mut reg, g.clone());
        super::super::dispatch_main::install(&mut reg, &g);
        install(&mut reg, &g);
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 0x1000);
        let imports = [
            (format!("_{FLAGS_DESC}"), 0x9100),
            (format!("_{FLAGS_CONF}"), 0x9108),
            (format!("_{ARRAY_CONF}"), 0x9110),
            ("__swiftEmptyArrayStorage".into(), 0x9118),
            ("__NSConcreteStackBlock".into(), 0x9120),
            ("__NSConcreteGlobalBlock".into(), 0x9128),
            ("__Block_copy".into(), 0x9130),
            ("__dispatch_main_q".into(), 0x9138),
            (format!("_{ASYNC}"), 0x9140),
            ("_dispatch_async".into(), 0x9148),
        ]
        .into_iter()
        .map(|(name, stub_addr)| ResolvedImport {
            name,
            library: None,
            stub_addr,
            known: true,
        })
        .collect::<Vec<_>>();
        reg.set_resolved_imports(&imports);
        let StubOutcome::Return2(flags, 0) = call(&mut reg, &mut m, FLAGS, [0; 8], 0, 0) else {
            panic!("flags metadata")
        };
        let vwt = m.read_u64(flags - 8).unwrap();
        assert_eq!(m.read_u64(vwt + 64).unwrap(), 8);
        assert_eq!(m.read_u64(vwt + 72).unwrap(), 8);
        assert_eq!(m.read_u32(vwt + 80).unwrap(), 7);
        let StubOutcome::Return2(direct_array, 0) = call(
            &mut reg,
            &mut m,
            "$sSaMa",
            [0xff, flags, 0, 0, 0, 0, 0, 0],
            0,
            0,
        ) else {
            panic!("generic Array metadata")
        };
        // Exact compiler Array<DispatchWorkItemFlags> symbolic expression.
        m.write_bytes(0x1160, b"Say\x02").unwrap();
        m.write_u32(0x1164, 0x2c).unwrap();
        m.write_bytes(0x1168, b"G").unwrap();
        m.write_u64(0x1190, 0x9100).unwrap();
        let StubOutcome::Return(array) = call(
            &mut reg,
            &mut m,
            "swift_getTypeByMangledNameInContext",
            [0x1160, 9, 0, 0, 0, 0, 0, 0],
            0,
            0,
        ) else {
            panic!("flags array")
        };
        assert_eq!(array, direct_array);
        assert_eq!(
            call(
                &mut reg,
                &mut m,
                "$sSaMa",
                [0x1ff, flags, 0, 0, 0, 0, 0, 0],
                0,
                0
            ),
            StubOutcome::Return2(array, 0)
        );
        assert_eq!(
            call(
                &mut reg,
                &mut m,
                "$sSaMa",
                [0x200, flags, 0, 0, 0, 0, 0, 0],
                0,
                0
            ),
            StubOutcome::Exit(134)
        );
        // The real lazy metadata/witness cache calls Array metadata with
        // the request in x0 and the previously resolved element in x1.
        assert_eq!(
            call(
                &mut reg,
                &mut m,
                "$sSaMa",
                [0xff, flags, 0, 0, 0, 0, 0, 0],
                0,
                0
            ),
            StubOutcome::Return2(array, 0)
        );
        assert_eq!(
            call(
                &mut reg,
                &mut m,
                "$sSaMa",
                [0, flags, 0, 0, 0, 0, 0, 0],
                0,
                0
            ),
            StubOutcome::Return2(array, 0)
        );
        assert_eq!(
            call(
                &mut reg,
                &mut m,
                "$sSaMa",
                [0xff, array, 0, 0, 0, 0, 0, 0],
                0,
                0
            ),
            StubOutcome::Exit(134)
        );
        assert_eq!(
            call(
                &mut reg,
                &mut m,
                "$sSaMa",
                [0xff, 0, 0, 0, 0, 0, 0, 0],
                0,
                0
            ),
            StubOutcome::Exit(134)
        );
        let StubOutcome::Return(fw) = call(
            &mut reg,
            &mut m,
            "swift_getWitnessTable",
            [0x9108, flags, 0, 0, 0, 0, 0, 0],
            0,
            0,
        ) else {
            panic!("flags witness")
        };
        let StubOutcome::Return(aw) = call(
            &mut reg,
            &mut m,
            "swift_getWitnessTable",
            [0x9110, array, 0, 0, 0, 0, 0, 0],
            0,
            0,
        ) else {
            panic!("flags array witness")
        };
        m.write_u64(0x1140, 0x9118).unwrap();
        m.write_u64(0x1150, u64::MAX).unwrap();
        assert_eq!(
            call(
                &mut reg,
                &mut m,
                EMPTY_SET,
                [0x1140, array, aw, flags, aw, 0, 0, 0],
                0x1150,
                flags
            ),
            StubOutcome::Exit(134)
        );
        assert_eq!(m.read_u64(0x1150).unwrap(), u64::MAX);
        assert_eq!(
            call(
                &mut reg,
                &mut m,
                EMPTY_SET,
                [0x1140, array, aw, flags, fw, 0, 0, 0],
                0x1150,
                flags
            ),
            StubOutcome::Return(0)
        );
        assert_eq!(m.read_u64(0x1150).unwrap(), 0);
        assert_eq!(
            call(
                &mut reg,
                &mut m,
                "$s8Dispatch0A3QoSV11unspecifiedACvgZ",
                [0; 8],
                0x1100,
                0
            ),
            StubOutcome::Return(0)
        );
        m.write_bytes(0x1180, b"queue").unwrap();
        let StubOutcome::Return(q) = call(
            &mut reg,
            &mut m,
            QUEUE_INIT,
            [0x1180, 5, 0x1100, 0x1120, 0x1130, 0, 0, 0],
            0,
            0,
        ) else {
            panic!("default queue")
        };
        // An actual guest block plus copy helper. The helper increments its
        // own counter, the invoke reads copied captures (marker=2*marker+value).
        for (addr, words) in [
            (
                0x1400u64,
                &[
                    0xa9420801, 0xf9400023, 0xd37ff863, 0x8b020063, 0xf9000023, 0xd65f03c0,
                ][..],
            ),
            (
                0x1460,
                &[0xd282a209, 0xf940012a, 0x9100054a, 0xf900012a, 0xd65f03c0][..],
            ),
            (0x1480, &[0xd65f03c0][..]),
        ] {
            for (i, &word) in words.iter().enumerate() {
                m.write_u32(addr + i as u64 * 4, word).unwrap();
            }
        }
        m.mark_image_executable(0x1400, 0x100);
        m.write_u64(0x1200, 0x9120).unwrap();
        m.write_u32(0x1208, BLOCK_HAS_COPY_DISPOSE).unwrap();
        m.write_u64(0x1210, 0x1400).unwrap();
        m.write_u64(0x1218, 0x1300).unwrap();
        m.write_u64(0x1220, 0x1500).unwrap();
        m.write_u64(0x1228, 3).unwrap();
        m.write_u64(0x1308, 48).unwrap();
        m.write_u64(0x1310, 0x1460).unwrap();
        m.write_u64(0x1318, 0x1480).unwrap();
        let mut machine = Machine::new(
            CpuState::new(0x1600, 0x1f00),
            m,
            reg,
            vec![imports[6].clone(), imports[8].clone(), imports[9].clone()],
        );
        let block = machine
            .call_guest_callback(0x9130, &[0x1200], &[], 256)
            .unwrap() as u64;
        assert_ne!(block, 0x1200);
        assert_eq!(machine.memory.read_u64(0x1510).unwrap(), 1); // real copy helper
        assert!(g
            .lock()
            .unwrap()
            .block_copies
            .lock()
            .unwrap()
            .contains(&block));
        machine.memory.write_u64(0x1228, 99).unwrap(); // caller reuses stack
                                                       // Real width/copy witness with nonzero option bits.
        machine.memory.write_u64(0x1540, 0x1234).unwrap();
        let copy = machine.memory.read_u64(vwt + 16).unwrap();
        machine
            .call_guest_callback(copy, &[0x1548, 0x1540, flags], &[], 128)
            .unwrap();
        assert_eq!(machine.memory.read_u64(0x1548).unwrap(), 0x1234);
        let args = [0, 0x1100, 0x1150, block, 0, 0, 0, 0];
        let mut bad = args;
        bad[0] = 1;
        assert_eq!(
            call(&mut machine.stubs, &mut machine.memory, ASYNC, bad, 0, q),
            StubOutcome::Exit(134)
        );
        machine.memory.write_bytes(0x1100, &[4]).unwrap();
        assert_eq!(
            call(&mut machine.stubs, &mut machine.memory, ASYNC, args, 0, q),
            StubOutcome::Exit(134)
        );
        machine.memory.write_bytes(0x1100, &[5]).unwrap();
        machine.memory.write_u64(0x1150, 1).unwrap();
        assert_eq!(
            call(&mut machine.stubs, &mut machine.memory, ASYNC, args, 0, q),
            StubOutcome::Exit(134)
        );
        machine.memory.write_u64(0x1150, 0).unwrap();
        bad = args;
        bad[3] = 0x1200;
        assert_eq!(
            call(&mut machine.stubs, &mut machine.memory, ASYNC, bad, 0, q),
            StubOutcome::Exit(134)
        );
        assert_eq!(
            call(&mut machine.stubs, &mut machine.memory, ASYNC, args, 0, q),
            StubOutcome::Return(0)
        );
        assert_eq!(machine.memory.read_u64(0x1500).unwrap(), 0); // queued, not inline/fake
        machine.service_idle_workers(4).unwrap();
        machine.service_idle_workers(4).unwrap();
        assert_eq!(machine.memory.read_u64(0x1500).unwrap(), 3);
        assert_eq!(machine.memory.read_u64(0x1510).unwrap(), 1);
        assert!(machine.memory.is_mapped(block, 48)); // retained in session-owned arena
        assert_eq!(machine.cpu.pc, 0x1600);
        let main = call(
            &mut machine.stubs,
            &mut machine.memory,
            "$sSo17OS_dispatch_queueC8DispatchE4mainABvgZ",
            [0; 8],
            0,
            0,
        );
        assert_eq!(main, StubOutcome::Return(0x9138));
        assert_eq!(
            call(
                &mut machine.stubs,
                &mut machine.memory,
                "dispatch_get_main_queue",
                [0; 8],
                0,
                0
            ),
            main
        );
        assert_eq!(
            call(
                &mut machine.stubs,
                &mut machine.memory,
                ASYNC,
                args,
                0,
                0x9139
            ),
            StubOutcome::Exit(134)
        );
        assert_eq!(
            call(
                &mut machine.stubs,
                &mut machine.memory,
                ASYNC,
                bad,
                0,
                0x9138
            ),
            StubOutcome::Exit(134)
        );
        // Real guest worker submits a Swift main queue callback through the stub,
        // setting x20 to the exact main identity. The callback remains deferred
        // until the main run-loop service, and runs with the arena-owned block.
        for (i, w) in [
            0xaa0003e9u32,
            0xd2800000,
            0xa9400921,
            0xa9415123,
            0xf9401130,
            0xd61f0200,
        ]
        .into_iter()
        .enumerate()
        {
            machine.memory.write_u32(0x1490 + 4 * i as u64, w).unwrap();
        }
        for (i, w) in [0x1100, 0x1150, block, 0x9138, 0x9140]
            .into_iter()
            .enumerate()
        {
            machine.memory.write_u64(0x1580 + 8 * i as u64, w).unwrap();
        }
        machine
            .stubs
            .guest_async_mailbox()
            .lock()
            .unwrap()
            .submit(GuestAsyncJob {
                queue: q,
                entry: 0x1490,
                argument: 0x1580,
                scratch: None,
            })
            .unwrap();
        machine.service_idle_workers(4).unwrap();
        machine.service_idle_workers(4).unwrap();
        assert_eq!(machine.memory.read_u64(0x1500).unwrap(), 3);
        let jobs = g.lock().unwrap().take_main_work();
        assert_eq!(jobs.len(), 1);
        let (action, bytes) = &jobs[0];
        assert!(bytes.is_none());
        assert_eq!(action.target, block);
        assert_eq!(action.imp, 0x1400);
        machine
            .call_guest_callback(
                action.imp,
                &[action.target, action.selector, action.sender],
                &[],
                256,
            )
            .unwrap();
        assert_eq!(machine.memory.read_u64(0x1500).unwrap(), 9); // 2*3+3
        assert_eq!(machine.memory.read_u64(0x1510).unwrap(), 1); // no duplicate copy
        assert!(g.lock().unwrap().take_main_work().is_empty());
        machine.service_idle_workers(4).unwrap();
        assert_eq!(machine.memory.read_u64(0x1500).unwrap(), 9);

        // Haptics uses the actual indirect userInitiated QoSClass (tag3),
        // creating an immortal global queue whose C and Swift identities agree.
        machine.memory.write_bytes(0x11a0, &[3]).unwrap();
        let StubOutcome::Return(global) = call(
            &mut machine.stubs,
            &mut machine.memory,
            GLOBAL,
            [0x11a0, 0, 0, 0, 0, 0, 0, 0],
            0,
            0,
        ) else {
            panic!("global queue")
        };
        assert_ne!(global, 0);
        assert_ne!(global, q);
        assert_ne!(global, 0x9138);
        assert_eq!(
            g.lock().unwrap().objc.object_class(global),
            Some("OS_dispatch_queue")
        );
        for ident in [2, 0x19] {
            assert_eq!(
                call(
                    &mut machine.stubs,
                    &mut machine.memory,
                    "dispatch_get_global_queue",
                    [ident, 0, 0, 0, 0, 0, 0, 0],
                    0,
                    0
                ),
                StubOutcome::Return(global)
            );
        }
        assert_eq!(
            call(
                &mut machine.stubs,
                &mut machine.memory,
                GLOBAL,
                [0x11a0, 0, 0, 0, 0, 0, 0, 0],
                0,
                0
            ),
            StubOutcome::Return(global)
        );
        assert_eq!(
            call(
                &mut machine.stubs,
                &mut machine.memory,
                "dispatch_get_global_queue",
                [0x19, 1, 0, 0, 0, 0, 0, 0],
                0,
                0
            ),
            StubOutcome::Return(0)
        );
        machine.memory.write_bytes(0x11a0, &[6]).unwrap();
        assert_eq!(
            call(
                &mut machine.stubs,
                &mut machine.memory,
                GLOBAL,
                [0x11a0, 0, 0, 0, 0, 0, 0, 0],
                0,
                0
            ),
            StubOutcome::Exit(134)
        );
        machine.memory.write_bytes(0x11a0, &[5]).unwrap();
        let StubOutcome::Return(default) = call(
            &mut machine.stubs,
            &mut machine.memory,
            GLOBAL,
            [0x11a0, 0, 0, 0, 0, 0, 0, 0],
            0,
            0,
        ) else {
            panic!("default global")
        };
        assert_ne!(default, global);
        assert_eq!(
            call(
                &mut machine.stubs,
                &mut machine.memory,
                "dispatch_get_global_queue",
                [0, 0, 0, 0, 0, 0, 0, 0],
                0,
                0
            ),
            StubOutcome::Return(default)
        );
        // True worker execution, not inline or main queue. The original Swift
        // already-copied block retains its captured 3, not reused stack 99.
        assert_eq!(
            call(
                &mut machine.stubs,
                &mut machine.memory,
                ASYNC,
                args,
                0,
                global
            ),
            StubOutcome::Return(0)
        );
        assert_eq!(machine.memory.read_u64(0x1500).unwrap(), 9);
        machine.service_idle_workers(4).unwrap();
        assert_eq!(machine.memory.read_u64(0x1500).unwrap(), 21);
        assert!(g.lock().unwrap().take_main_work().is_empty());
        // The C SDK path passes a stack Block with copy/dispose helpers.
        // Dispatch must execute its actual copy helper before returning, then
        // run the copied capture after the original stack is overwritten.
        machine
            .call_guest_callback(0x9148, &[global, 0x1200], &[], 256)
            .unwrap();
        assert_eq!(machine.memory.read_u64(0x1510).unwrap(), 2);
        assert_eq!(machine.memory.read_u64(0x1500).unwrap(), 21);
        machine.memory.write_u64(0x1228, 777).unwrap();
        machine.service_idle_workers(4).unwrap();
        assert_eq!(machine.memory.read_u64(0x1500).unwrap(), 141); // 2*21+99
        assert_eq!(machine.memory.read_u64(0x1510).unwrap(), 2);
    }

    #[test]
    fn private_async_stack_block_copy_and_fifo_run_on_guest_workers() {
        use wineglass_runtime::{CpuState, Machine};
        let g = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::new();
        install(&mut reg, &g);
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 0x1000);
        reg.set_resolved_imports(&[
            ResolvedImport {
                name: "__NSConcreteStackBlock".into(),
                library: None,
                stub_addr: 0x9000,
                known: true,
            },
            ResolvedImport {
                name: "__NSConcreteMallocBlock".into(),
                library: None,
                stub_addr: 0x9010,
                known: true,
            },
            ResolvedImport {
                name: "__NSConcreteGlobalBlock".into(),
                library: None,
                stub_addr: 0x9020,
                known: true,
            },
        ]);
        m.write_bytes(0x1140, b"queue").unwrap();
        m.write_bytes(0x1100, &[5]).unwrap();
        let StubOutcome::Return(q) = call(
            &mut reg,
            &mut m,
            QUEUE_INIT,
            [0x1140, 5, 0x1100, 0x1120, 0x1130, 0, 0, 0],
            0,
            0,
        ) else {
            panic!("default queue");
        };
        // ARM64 block body: load captures (marker ptr, value), marker=2*marker+value.
        for (i, w) in [
            0xa9420801, 0xf9400023, 0xd37ff863, 0x8b020063, 0xf9000023, 0xd65f03c0,
        ]
        .into_iter()
        .enumerate()
        {
            m.write_u32(0x1400 + i as u64 * 4, w).unwrap();
        }
        m.write_u64(0x1200, 0x9000).unwrap();
        m.write_u32(0x1208, BLOCK_HAS_COPY_DISPOSE).unwrap();
        m.write_u64(0x1210, 0x1400).unwrap();
        m.write_u64(0x1218, 0x1300).unwrap();
        m.write_u64(0x1220, 0x1500).unwrap();
        m.write_u64(0x1308, 48).unwrap();
        let args = [q, 0x1200, 0, 0, 0, 0, 0, 0];
        assert_eq!(
            call(&mut reg, &mut m, "dispatch_async", args, 0, 0),
            StubOutcome::Exit(134)
        ); // must not lose copy/dispose ownership
        m.write_u32(0x1208, 0).unwrap();
        for value in [1, 2] {
            m.write_u64(0x1228, value).unwrap();
            assert_eq!(
                call(&mut reg, &mut m, "dispatch_async", args, 0, 0),
                StubOutcome::Return(0)
            );
        }
        m.write_u64(0x1228, 99).unwrap();
        assert_eq!(m.read_u64(0x1500).unwrap(), 0);
        assert_eq!(
            call(
                &mut reg,
                &mut m,
                "dispatch_sync_f",
                [q, 0, 0x1400, 0, 0, 0, 0, 0],
                0,
                0
            ),
            StubOutcome::Exit(134)
        ); // cannot overtake FIFO
        let mut machine = Machine::new(CpuState::new(0x1600, 0x1f00), m, reg, vec![]);
        machine.service_idle_workers(4).unwrap();
        assert_eq!(machine.memory.read_u64(0x1500).unwrap(), 4);
        assert_eq!(machine.cpu.pc, 0x1600);
    }
}
