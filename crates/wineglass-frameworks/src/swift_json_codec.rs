//! Local Swift Foundation JSONEncoder/JSONDecoder construction and options.
//! These resilient SDK classes are represented by bounded Wineglass-owned
//! objects with a guest address-point header and explicit private option
//! storage. No Apple class descriptor, protocol conformance or Codable
//! output is fabricated. Only the observed constructor/property ABI is
//! supported; generic encode/decode require actual nested Encoder/Decoder
//! existentials and guest Codable witnesses and therefore fail explicitly.
use super::{stub_handler, GuestMemory, StubOutcome, StubRegistry};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use wineglass_runtime::stubs::StubArgs;

const MAX_CODECS: usize = 1024;
// Native object header, then three private 64-bit option slots.
const OBJECT_SIZE: u64 = 40;
const FORMAT: u64 = 16;
const DATE: u64 = 24;
const KEY: u64 = 32;
const SUPPORTED_FORMAT_BITS: u64 = 1 | 2 | 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Encoder,
    Decoder,
    Formatting,
    EncodingDate,
    DecodingDate,
    EncodingKey,
    DecodingKey,
}
impl Kind {
    fn index(self) -> usize {
        self as usize
    }
    fn is_codec(self) -> bool {
        matches!(self, Self::Encoder | Self::Decoder)
    }
}
#[derive(Default)]
struct State {
    metadata: [Option<u64>; 7],
    instances: HashMap<u64, Kind>,
}

fn fail(operation: &str) -> StubOutcome {
    eprintln!("[wineglass:swift-json] unsupported {operation}");
    StubOutcome::Exit(134)
}

fn value_metadata(mem: &mut GuestMemory, base: u64, meta: u64, kind: Kind) -> Option<()> {
    let vwt = base + 0x200;
    let code = base + 0x300;
    // All supported represented cases are payload-free. Values use one u64
    // (OutputFormatting's actual UInt bitset, or our own local enum tag).
    // Other operations/trailing payload cases deliberately trap instead of
    // masquerading as valid date formatter/closure-bearing Swift enums.
    let words = [
        0xf9400028, 0xf9000008, 0xd65f03c0, // load/store/return destination
        0xb9400000, 0xd65f03c0, // getEnumTag
        0x7100043f, 0x54000088, // cmp tag,1; b.hi unsupported
        0xb9000001, 0xb900041f, 0xd65f03c0, // inject tag, clear upper 32 bits
        0xd4200000, // unsupported operation
    ];
    for (i, word) in words.into_iter().enumerate() {
        mem.write_u32(code + 4 * i as u64, word).ok()?;
    }
    let is_enum = kind != Kind::Formatting;
    mem.write_u64(meta - 8, vwt).ok()?;
    mem.write_u64(meta, if is_enum { 0x201 } else { 0x200 })
        .ok()?;
    for (off, p) in [
        (0, code),
        (8, code + 8),
        (0x10, code),
        (0x18, code),
        (0x20, code),
        (0x28, code),
        (0x30, code + 40),
        (0x38, code + 40), // unsupported enclosing single-payload enums
        (0x40, 8),
        (0x48, 8),
        (0x50, 7 | if is_enum { 0x200000 } else { 0 }),
        (0x58, code + 12),
        (0x60, code + 8),
        (0x68, code + 20),
    ] {
        mem.write_u64(vwt + off, p).ok()?;
    }
    Some(())
}

fn metadata(state: &mut State, mem: &mut GuestMemory, kind: Kind) -> Option<u64> {
    if let Some(meta) = state.metadata[kind.index()] {
        return Some(meta);
    }
    let base = mem.allocate_scratch(4096)?;
    let meta = base + 0x100;
    // The guest's Darwin Swift class allocator reads these ABI fields from
    // imported resilient class metadata. We define our own storage size and
    // alignment, not an assertion about Apple's opaque private class layout.
    let valid = if kind.is_codec() {
        (|| {
            mem.write_u64(meta, 0).ok()?;
            mem.write_u32(meta + 0x30, OBJECT_SIZE as u32).ok()?;
            mem.write_bytes(meta + 0x34, &7u16.to_le_bytes()).ok()?;
            Some(())
        })()
    } else {
        value_metadata(mem, base, meta, kind)
    };
    if valid.is_none() {
        mem.release_scratch(base);
        return None;
    }
    state.metadata[kind.index()] = Some(meta);
    Some(meta)
}

fn init(state: &mut State, mem: &mut GuestMemory, a: &StubArgs, kind: Kind) -> Option<u64> {
    let object = a.all_regs[20];
    let meta = state.metadata[kind.index()]?;
    if object == 0
        || object % 8 != 0
        || !mem.is_mapped(object, OBJECT_SIZE)
        || mem.read_u64(object).ok()? != meta
        || state.instances.len() >= MAX_CODECS
        || state.instances.contains_key(&object)
    {
        return None;
    }
    // The documented Foundation defaults: empty formatting, deferred-to-Date,
    // useDefaultKeys. Data strategy base64, nonconforming float .throw and
    // empty userInfo are implicit while those properties remain unsupported.
    mem.write_bytes(object + FORMAT, &[0; 24]).ok()?;
    state.instances.insert(object, kind);
    Some(object)
}

fn set_option(
    state: &State,
    mem: &mut GuestMemory,
    a: &StubArgs,
    owner: Kind,
    offset: u64,
) -> Option<()> {
    let object = a.all_regs[20];
    if state.instances.get(&object) != Some(&owner)
        || !mem.is_mapped(object, OBJECT_SIZE)
        || mem.read_u64(object).ok() != state.metadata[owner.index()]
    {
        return None;
    }
    let value = mem.read_u64(a.args[0]).ok()?;
    // Key decoding only exposes .useDefaultKeys; encoding additionally snake
    // case. Date encode/decode only expose .deferredToDate and .iso8601.
    let valid = match offset {
        FORMAT => owner == Kind::Encoder && value & !SUPPORTED_FORMAT_BITS == 0,
        DATE => value <= 1,
        KEY => value <= if owner == Kind::Encoder { 1 } else { 0 },
        _ => false,
    };
    if !valid {
        return None;
    }
    mem.write_u64(object.checked_add(offset)?, value).ok()
}

pub(super) fn install(reg: &mut StubRegistry) {
    let state = Arc::new(Mutex::new(State::default()));
    for (name, kind) in [
        ("$s10Foundation11JSONEncoderCMa", Kind::Encoder),
        ("$s10Foundation11JSONDecoderCMa", Kind::Decoder),
        (
            "$s10Foundation11JSONEncoderC16OutputFormattingVMa",
            Kind::Formatting,
        ),
        (
            "$s10Foundation11JSONEncoderC20DateEncodingStrategyOMa",
            Kind::EncodingDate,
        ),
        (
            "$s10Foundation11JSONDecoderC20DateDecodingStrategyOMa",
            Kind::DecodingDate,
        ),
        (
            "$s10Foundation11JSONEncoderC19KeyEncodingStrategyOMa",
            Kind::EncodingKey,
        ),
        (
            "$s10Foundation11JSONDecoderC19KeyDecodingStrategyOMa",
            Kind::DecodingKey,
        ),
    ] {
        let st = state.clone();
        reg.register(
            name,
            stub_handler(move |_, mem, _| {
                metadata(&mut st.lock().unwrap(), mem, kind).map_or_else(
                    || fail("metadata allocation"),
                    |m| StubOutcome::Return2(m, 0),
                )
            }),
        );
    }
    for (name, kind) in [
        ("$s10Foundation11JSONEncoderCACycfc", Kind::Encoder),
        ("$s10Foundation11JSONDecoderCACycfc", Kind::Decoder),
    ] {
        let st = state.clone();
        reg.register(
            name,
            stub_handler(move |a, mem, _| {
                init(&mut st.lock().unwrap(), mem, a, kind)
                    .map_or_else(|| fail("constructor self"), StubOutcome::Return)
            }),
        );
    }
    for (name, value) in [
        (
            "$s10Foundation11JSONEncoderC16OutputFormattingV10sortedKeysAEvgZ",
            2,
        ),
        (
            "$s10Foundation11JSONEncoderC16OutputFormattingV13prettyPrintedAEvgZ",
            1,
        ),
    ] {
        reg.register(
            name,
            stub_handler(move |a, mem, _| {
                if mem.write_u64(a.all_regs[8], value).is_err() {
                    fail("OutputFormatting destination")
                } else {
                    StubOutcome::Return(0)
                }
            }),
        );
    }
    // Resilient enum case symbols are data, not callable handlers. Our local
    // representations and VWT tag operations agree on these semantic tags;
    // they are not claims about private iOS enum discriminator numbers.
    for (name,tag) in [
        ("$s10Foundation11JSONEncoderC20DateEncodingStrategyO7iso8601yA2EmFWC",1),
        ("$s10Foundation11JSONEncoderC20DateEncodingStrategyO9formattedyAESo15NSDateFormatterCcAEmFWC",2),
        ("$s10Foundation11JSONDecoderC20DateDecodingStrategyO7iso8601yA2EmFWC",1),
        ("$s10Foundation11JSONEncoderC19KeyEncodingStrategyO18convertToSnakeCaseyA2EmFWC",1),
        ("$s10Foundation11JSONDecoderC19KeyDecodingStrategyO14useDefaultKeysyA2EmFWC",0),
    ] {reg.register_data_word_u32(name,tag);}
    for (name, owner, offset) in [
        (
            "$s10Foundation11JSONEncoderC16outputFormattingAC06OutputD0VvsTj",
            Kind::Encoder,
            FORMAT,
        ),
        (
            "$s10Foundation11JSONEncoderC20dateEncodingStrategyAC04DatedE0OvsTj",
            Kind::Encoder,
            DATE,
        ),
        (
            "$s10Foundation11JSONDecoderC20dateDecodingStrategyAC04DatedE0OvsTj",
            Kind::Decoder,
            DATE,
        ),
        (
            "$s10Foundation11JSONEncoderC19keyEncodingStrategyAC03KeydE0OvsTj",
            Kind::Encoder,
            KEY,
        ),
        (
            "$s10Foundation11JSONDecoderC19keyDecodingStrategyAC03KeydE0OvsTj",
            Kind::Decoder,
            KEY,
        ),
    ] {
        let st = state.clone();
        reg.register(
            name,
            stub_handler(move |a, mem, _| {
                set_option(&st.lock().unwrap(), mem, a, owner, offset)
                    .map_or_else(|| fail("option setter"), |_| StubOutcome::Return(0))
            }),
        );
    }
    for (name, operation) in [
        (
            "$s10Foundation11JSONEncoderC16outputFormattingAC06OutputD0VvMTj",
            "OutputFormatting modify coroutine",
        ),
        (
            "$s10Foundation11JSONEncoderC6encodeyAA4DataVxKSERzlFTj",
            "generic Encodable witness dispatch",
        ),
        (
            "$s10Foundation11JSONDecoderC6decode_4fromxxm_AA4DataVtKSeRzlFTj",
            "generic Decodable witness dispatch",
        ),
    ] {
        reg.register(name, stub_handler(move |_, _, _| fail(operation)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const ENC_META: &str = "$s10Foundation11JSONEncoderCMa";
    const ENC_INIT: &str = "$s10Foundation11JSONEncoderCACycfc";
    const DEC_META: &str = "$s10Foundation11JSONDecoderCMa";
    const DEC_INIT: &str = "$s10Foundation11JSONDecoderCACycfc";
    fn meta(reg: &mut StubRegistry, mem: &mut GuestMemory, name: &str) -> u64 {
        match reg.dispatch(name, [0; 8], 0, 0, 0, mem) {
            Some(StubOutcome::Return2(m, 0)) => m,
            x => panic!("{x:?}"),
        }
    }
    fn send(
        reg: &mut StubRegistry,
        mem: &mut GuestMemory,
        name: &str,
        obj: u64,
        x0: u64,
        x8: u64,
    ) -> StubOutcome {
        let mut regs = [0; 31];
        regs[20] = obj;
        regs[8] = x8;
        reg.dispatch_fp(name, [x0, 0, 0, 0, 0, 0, 0, 0], [0; 8], 0, 0, 0, regs, mem)
            .unwrap()
    }
    #[test]
    fn constructors_use_distinct_stable_metadata_and_real_default_storage() {
        let mut reg = StubRegistry::new();
        install(&mut reg);
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        let em = meta(&mut reg, &mut mem, ENC_META);
        let dm = meta(&mut reg, &mut mem, DEC_META);
        assert_ne!(em, dm);
        assert_eq!(meta(&mut reg, &mut mem, ENC_META), em);
        assert_eq!(mem.read_u32(em + 0x30).unwrap(), OBJECT_SIZE as u32);
        mem.write_u64(0x1100, em).unwrap();
        mem.write_u64(0x1200, dm).unwrap();
        mem.write_u64(0x1100 + FORMAT, 99).unwrap();
        assert_eq!(
            send(&mut reg, &mut mem, ENC_INIT, 0x1100, 0, 0),
            StubOutcome::Return(0x1100)
        );
        assert_eq!(
            send(&mut reg, &mut mem, DEC_INIT, 0x1200, 0, 0),
            StubOutcome::Return(0x1200)
        );
        for p in [0x1100, 0x1200] {
            for off in [FORMAT, DATE, KEY] {
                assert_eq!(mem.read_u64(p + off).unwrap(), 0);
            }
        }
        assert_eq!(
            send(&mut reg, &mut mem, ENC_INIT, 0x1200, 0, 0),
            StubOutcome::Exit(134)
        );
    }
    #[test]
    fn indirect_options_getters_and_setters_preserve_semantics() {
        let mut reg = StubRegistry::new();
        install(&mut reg);
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        let em = meta(&mut reg, &mut mem, ENC_META);
        mem.write_u64(0x1100, em).unwrap();
        assert_eq!(
            send(&mut reg, &mut mem, ENC_INIT, 0x1100, 0, 0),
            StubOutcome::Return(0x1100)
        );
        assert_eq!(
            send(
                &mut reg,
                &mut mem,
                "$s10Foundation11JSONEncoderC16OutputFormattingV10sortedKeysAEvgZ",
                0,
                0,
                0x1200
            ),
            StubOutcome::Return(0)
        );
        assert_eq!(mem.read_u64(0x1200).unwrap(), 2);
        let set = "$s10Foundation11JSONEncoderC16outputFormattingAC06OutputD0VvsTj";
        assert_eq!(
            send(&mut reg, &mut mem, set, 0x1100, 0x1200, 0),
            StubOutcome::Return(0)
        );
        assert_eq!(mem.read_u64(0x1100 + FORMAT).unwrap(), 2);
        mem.write_u64(0x1200, 1).unwrap();
        assert_eq!(
            send(
                &mut reg,
                &mut mem,
                "$s10Foundation11JSONEncoderC20dateEncodingStrategyAC04DatedE0OvsTj",
                0x1100,
                0x1200,
                0
            ),
            StubOutcome::Return(0)
        );
        assert_eq!(mem.read_u64(0x1100 + DATE).unwrap(), 1);
        assert_eq!(
            send(
                &mut reg,
                &mut mem,
                "$s10Foundation11JSONEncoderC19keyEncodingStrategyAC03KeydE0OvsTj",
                0x1100,
                0x1200,
                0
            ),
            StubOutcome::Return(0)
        );
        assert_eq!(mem.read_u64(0x1100 + KEY).unwrap(), 1);
        mem.write_u64(0x1200, 16).unwrap();
        assert_eq!(
            send(&mut reg, &mut mem, set, 0x1100, 0x1200, 0),
            StubOutcome::Exit(134)
        );
        assert_eq!(mem.read_u64(0x1100 + FORMAT).unwrap(), 2);
    }
    #[test]
    fn metadata_and_enum_data_symbols_do_not_fabricate_codable_results() {
        let mut reg = StubRegistry::new();
        install(&mut reg);
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        let m = meta(
            &mut reg,
            &mut mem,
            "$s10Foundation11JSONEncoderC20DateEncodingStrategyOMa",
        );
        let w = mem.read_u64(m - 8).unwrap();
        assert_eq!(mem.read_u64(w + 0x40).unwrap(), 8);
        assert_eq!(mem.read_u64(w + 0x48).unwrap(), 8);
        assert_eq!(
            reg.data_word_u32(
                "_$s10Foundation11JSONEncoderC20DateEncodingStrategyO7iso8601yA2EmFWC"
            ),
            Some(1)
        );
        assert_eq!(reg.data_word_u32("_$s10Foundation11JSONEncoderC20DateEncodingStrategyO9formattedyAESo15NSDateFormatterCcAEmFWC"),Some(2));
        mem.write_u64(0x1000, 0x1234).unwrap();
        for name in [
            "$s10Foundation11JSONEncoderC6encodeyAA4DataVxKSERzlFTj",
            "$s10Foundation11JSONDecoderC6decode_4fromxxm_AA4DataVtKSeRzlFTj",
        ] {
            assert_eq!(
                send(&mut reg, &mut mem, name, 0, 0, 0x1000),
                StubOutcome::Exit(134)
            );
            assert_eq!(mem.read_u64(0x1000).unwrap(), 0x1234);
        }
    }
}
