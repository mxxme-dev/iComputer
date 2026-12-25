//! Segment mapping, import-resolution plan, and entry-point handling.
//!
//! The loader produces an explicit load plan first (see `LoadPlan`), then
//! materializes it into isolated bounds-checked guest memory. Import slots
//! are pointed at synthetic stub addresses; the runtime intercepts fetch at
//! those addresses and dispatches to registered handlers (or fails with the
//! symbol name, library, and call site).

#[cfg(test)]
mod diagnostic_marker_tests;
mod swift_any_hashable;
mod swift_conformance_index;
mod swift_foundation_character_set;
mod swift_foundation_date;
mod swift_foundation_uuid;
mod swift_native_vwt;
mod swift_pod;
mod swift_string_hashable;
mod swift_string_vwt;
mod swift_void;
mod tlv;

use std::collections::BTreeMap;
use std::fmt;
use wineglass_macho::{ImportKind, MachO};
use wineglass_runtime::{
    CpuState, GuestMemory, Machine, ResolvedImport, StubRegistry, EXIT_SENTINEL, HEAP_BASE,
    HEAP_SIZE,
};

pub const STUB_REGION_BASE: u64 = 0x7F00_0000;
pub const STUB_STRIDE: u64 = 16;
pub const STACK_TOP: u64 = 0x7FFF_F000;
pub const STACK_SIZE: u64 = 0x10_0000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoaderError {
    Encrypted { cryptid: u32 },
    NoEntryPoint,
    NoSegments,
    ChainedFixupsUnsupported,
    Tls(&'static str),
    Data(&'static str),
    Memory(wineglass_runtime::memory::MemoryError),
}
impl fmt::Display for LoaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Encrypted { cryptid } => write!(
                f,
                "encrypted Mach-O rejected (cryptid={cryptid}); Wineglass does not bypass FairPlay/DRM — use an unencrypted, independently built binary"
            ),
            Self::NoEntryPoint => write!(f, "no entry point (LC_MAIN or LC_UNIXTHREAD) in Mach-O"),
            Self::NoSegments => write!(f, "no loadable segments in Mach-O"),
            Self::ChainedFixupsUnsupported => {
                write!(f, "LC_DYLD_CHAINED_FIXUPS present without classic bind info; phase 1 loader needs bind opcodes or indirect symbol pointers")
            }
            Self::Tls(reason) => write!(f, "Mach-O thread-local variables: {reason}"),
            Self::Data(reason) => write!(f, "Mach-O data import: {reason}"),
            Self::Memory(e) => write!(f, "{e}"),
        }
    }
}
impl std::error::Error for LoaderError {}
impl From<wineglass_runtime::memory::MemoryError> for LoaderError {
    fn from(e: wineglass_runtime::memory::MemoryError) -> Self {
        Self::Memory(e)
    }
}
type Result<T> = std::result::Result<T, LoaderError>;

#[derive(Debug, Clone)]
pub struct LoadPlan {
    pub entry_point: u64,
    pub segments_mapped: Vec<String>,
    pub resolved_imports: Vec<ResolvedImport>,
    pub missing_imports: Vec<String>,
    pub libraries: Vec<String>,
    pub warnings: Vec<String>,
}

impl LoadPlan {
    pub fn describe(&self) -> String {
        let mut s = String::new();
        s.push_str(&format!("entry point: 0x{:x}\n", self.entry_point));
        s.push_str(&format!(
            "segments mapped: {}\n",
            self.segments_mapped.join(", ")
        ));
        s.push_str("imports:\n");
        for r in &self.resolved_imports {
            s.push_str(&format!(
                "  {} stub=0x{:x} {} library={}\n",
                r.name,
                r.stub_addr,
                if r.known { "[stubbed]" } else { "[MISSING]" },
                r.library.as_deref().unwrap_or("-")
            ));
        }
        for w in &self.warnings {
            s.push_str(&format!("warning: {w}\n"));
        }
        s
    }
}

fn defined_symbols(macho: &MachO) -> BTreeMap<&str, u64> {
    macho
        .symbols
        .iter()
        .filter(|s| !s.is_undefined && s.is_external && s.section_ordinal != 0 && s.value != 0)
        .map(|s| (s.name.as_str(), s.value))
        .collect()
}

/// Build the load plan without executing anything.
pub fn build_plan(macho: &MachO, stubs: &StubRegistry) -> Result<LoadPlan> {
    if macho.is_encrypted() {
        let cryptid = macho.encryption.as_ref().map(|e| e.cryptid).unwrap_or(0);
        return Err(LoaderError::Encrypted { cryptid });
    }
    let entry_point = macho.entry_point.ok_or(LoaderError::NoEntryPoint)?;
    if macho.segments.iter().all(|s| s.name == "__PAGEZERO") {
        return Err(LoaderError::NoSegments);
    }
    let mut warnings = Vec::new();
    if macho.has_chained_fixups && macho.imports.is_empty() && macho.rebases.is_empty() {
        warnings.push("LC_DYLD_CHAINED_FIXUPS present but no chained binds/rebases decoded".into());
    }

    let local = defined_symbols(macho);
    // Unique import names, first-seen order (stable + readable in logs).
    let mut names: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for imp in &macho.imports {
        if imp.name.is_empty() || local.contains_key(imp.name.as_str()) {
            continue;
        }
        if seen.insert(imp.name.as_str()) {
            names.push(imp.name.clone());
        }
    }

    let mut library_for: BTreeMap<String, Option<String>> = BTreeMap::new();
    for imp in &macho.imports {
        if let Some(lib) = macho.library_for_ordinal(imp.library_ordinal) {
            library_for
                .entry(imp.name.clone())
                .or_insert_with(|| Some(lib.to_string()));
        }
    }

    let native_ref_vwt = ["_swift_retain", "_swift_release"]
        .iter()
        .all(|n| names.iter().any(|name| name.as_str() == *n) && stubs.has_handler(n))
        && swift_native_vwt::supports_library(
            library_for
                .get(swift_native_vwt::SYMBOL)
                .and_then(|v| v.as_deref()),
        );
    let unknown_ref_vwt = ["_swift_unknownObjectRetain", "_swift_unknownObjectRelease"]
        .iter()
        .all(|n| names.iter().any(|name| name.as_str() == *n) && stubs.has_handler(n))
        && swift_native_vwt::supports_library(
            library_for
                .get(swift_native_vwt::UNKNOWN_SYMBOL)
                .and_then(|v| v.as_deref()),
        );
    let bridge_ref_vwt = ["_swift_bridgeObjectRetain", "_swift_bridgeObjectRelease"]
        .iter()
        .all(|n| names.iter().any(|name| name.as_str() == *n) && stubs.has_handler(n))
        && swift_native_vwt::supports_library(
            library_for
                .get(swift_native_vwt::BRIDGE_SYMBOL)
                .and_then(|v| v.as_deref()),
        );
    let string_vwt = ["_swift_bridgeObjectRetain", "_swift_bridgeObjectRelease"]
        .iter()
        .all(|n| names.iter().any(|name| name.as_str() == *n) && stubs.has_handler(n))
        && swift_native_vwt::supports_library(
            library_for
                .get(swift_string_vwt::SYMBOL)
                .and_then(|v| v.as_deref()),
        );
    let thick_function_vwt = ["_swift_retain", "_swift_release"]
        .iter()
        .all(|n| names.iter().any(|name| name.as_str() == *n) && stubs.has_handler(n))
        && swift_native_vwt::supports_library(
            library_for
                .get(swift_string_vwt::THICK_FUNCTION_SYMBOL)
                .and_then(|v| v.as_deref()),
        );
    let string_hashable = string_vwt
        && swift_string_hashable::CALLBACKS
            .iter()
            .all(|n| stubs.has_handler(n))
        && !swift_string_hashable::DATA_SYMBOLS
            .iter()
            .any(|n| local.contains_key(n))
        && swift_string_hashable::DATA_SYMBOLS.iter().any(|n| {
            swift_native_vwt::supports_library(library_for.get(*n).and_then(|v| v.as_deref()))
        });
    let any_hashable = string_hashable
        && library_for.contains_key(swift_string_hashable::HASHABLE_TABLE)
        && swift_any_hashable::CALLBACKS
            .iter()
            .all(|n| stubs.has_handler(n))
        && !swift_any_hashable::SYMBOLS
            .iter()
            .any(|n| local.contains_key(n));
    let mut resolved = Vec::new();
    let mut missing = Vec::new();
    for (i, name) in names.into_iter().enumerate() {
        let known = stubs.has_handler(&name)
            || stubs.data_word_u32(&name).is_some()
            || (native_ref_vwt && name == swift_native_vwt::SYMBOL)
            || (unknown_ref_vwt && name == swift_native_vwt::UNKNOWN_SYMBOL)
            || (bridge_ref_vwt && name == swift_native_vwt::BRIDGE_SYMBOL)
            || (string_vwt && name == swift_string_vwt::SYMBOL)
            || (thick_function_vwt && name == swift_string_vwt::THICK_FUNCTION_SYMBOL)
            || swift_foundation_date::supports(
                &name,
                library_for.get(&name).and_then(|v| v.as_deref()),
            )
            || swift_foundation_uuid::supports(
                &name,
                library_for.get(&name).and_then(|v| v.as_deref()),
            )
            || (native_ref_vwt
                && swift_foundation_character_set::supports(
                    &name,
                    library_for.get(&name).and_then(|v| v.as_deref()),
                ))
            || ([
                swift_void::METADATA,
                swift_void::VWT,
                swift_void::BUILTIN_I64,
                swift_void::EMPTY_SET,
            ]
            .contains(&name.as_str())
                && swift_native_vwt::supports_library(
                    library_for.get(&name).and_then(|v| v.as_deref()),
                ))
            || (name == "_$sypN"
                && swift_native_vwt::supports_library(
                    library_for.get(&name).and_then(|v| v.as_deref()),
                ))
            || (any_hashable
                && swift_any_hashable::SYMBOLS.contains(&name.as_str())
                && swift_native_vwt::supports_library(
                    library_for.get(&name).and_then(|v| v.as_deref()),
                ))
            || (string_hashable
                && swift_string_hashable::DATA_SYMBOLS.contains(&name.as_str())
                && swift_native_vwt::supports_library(
                    library_for.get(&name).and_then(|v| v.as_deref()),
                ))
            || (name == swift_native_vwt::RAW_SYMBOL
                && swift_native_vwt::supports_library(
                    library_for.get(&name).and_then(|v| v.as_deref()),
                ))
            || swift_pod::supports(&name, library_for.get(&name).and_then(|v| v.as_deref()));
        if !known {
            missing.push(name.clone());
        }
        resolved.push(ResolvedImport {
            name: name.clone(),
            library: library_for.get(&name).cloned().unwrap_or(None),
            stub_addr: STUB_REGION_BASE + (i as u64) * STUB_STRIDE,
            known,
        });
    }

    Ok(LoadPlan {
        entry_point,
        segments_mapped: macho
            .segments
            .iter()
            .filter(|s| s.name != "__PAGEZERO")
            .map(|s| format!("{}@0x{:x}+0x{:x}", s.name, s.vmaddr, s.vmsize))
            .collect(),
        resolved_imports: resolved,
        missing_imports: missing,
        libraries: macho.libraries.clone(),
        warnings,
    })
}

/// Materialize a load plan into a ready-to-run `Machine`.
pub fn load(macho: &MachO, file_bytes: &[u8], mut stubs: StubRegistry) -> Result<Machine> {
    let mut plan = build_plan(macho, &stubs)?;
    // These private callbacks have no Mach-O relocation of their own. Allocate
    // dispatch slots only in the materialized machine, and only if all actual
    // String conformance functions and Swift SDK data symbols are supported.
    let model_string_hashable = plan.resolved_imports.iter().any(|r| {
        r.known
            && swift_string_hashable::DATA_SYMBOLS.contains(&r.name.as_str())
            && swift_native_vwt::supports_library(r.library.as_deref())
    }) && plan.resolved_imports.iter().any(|r| {
        r.name == swift_string_vwt::SYMBOL
            && r.known
            && swift_native_vwt::supports_library(r.library.as_deref())
    }) && swift_string_hashable::CALLBACKS
        .iter()
        .all(|n| stubs.has_handler(n));
    if model_string_hashable {
        for name in swift_string_hashable::CALLBACKS {
            if !plan.resolved_imports.iter().any(|r| r.name == name) {
                plan.resolved_imports.push(ResolvedImport {
                    name: name.into(),
                    library: None,
                    known: true,
                    stub_addr: STUB_REGION_BASE + plan.resolved_imports.len() as u64 * STUB_STRIDE,
                });
            }
        }
    }
    let model_any_hashable = model_string_hashable
        && plan.resolved_imports.iter().any(|r| {
            r.known
                && swift_any_hashable::SYMBOLS.contains(&r.name.as_str())
                && swift_native_vwt::supports_library(r.library.as_deref())
        });
    if model_any_hashable {
        for name in swift_any_hashable::CALLBACKS {
            if !plan.resolved_imports.iter().any(|r| r.name == name) {
                plan.resolved_imports.push(ResolvedImport {
                    name: name.into(),
                    library: None,
                    known: true,
                    stub_addr: STUB_REGION_BASE + plan.resolved_imports.len() as u64 * STUB_STRIDE,
                });
            }
        }
    }
    stubs.set_resolved_imports(&plan.resolved_imports);
    let mut memory = GuestMemory::new();

    // Map stub region + stack.
    let stub_region_size = ((plan.resolved_imports.len() as u64) + 2) * STUB_STRIDE + 0x1000;
    memory.map_region(STUB_REGION_BASE, stub_region_size);
    memory.map_region(STACK_TOP - STACK_SIZE, STACK_SIZE);
    memory.map_region(EXIT_SENTINEL & !0xFFF, 0x1000);
    memory.map_region(HEAP_BASE, HEAP_SIZE);

    // Map segments (skip __PAGEZERO reservation).
    for seg in &macho.segments {
        if seg.name == "__PAGEZERO" || seg.vmsize == 0 {
            continue;
        }
        memory.map_region(seg.vmaddr, seg.vmsize);
        if seg.filesize > 0 {
            let fileoff = macho.thin_offset + seg.fileoff as usize;
            let end = (fileoff + seg.filesize as usize).min(file_bytes.len());
            if fileoff < end {
                memory.write_bytes(seg.vmaddr, &file_bytes[fileoff..end])?;
                if seg.initprot & 4 != 0 {
                    memory.mark_image_executable(seg.vmaddr, (end - fileoff) as u64);
                }
            }
        }
    }

    // Apply internal rebases (e.g. from LC_DYLD_CHAINED_FIXUPS).
    for reb in &macho.rebases {
        let _ = memory.write_u64(reb.slot_vmaddr, reb.target_vmaddr);
    }

    let swift_conformances = swift_conformance_index::collect(macho, file_bytes.len(), &memory);
    memory.set_swift_conformance_descriptors(swift_conformances);
    // Data imports point at mapped guest bytes, not callable handlers.
    for import in &plan.resolved_imports {
        if let Some(value) = stubs.data_word_u32(&import.name) {
            memory.write_u32(import.stub_addr, value)?;
        }
    }

    // A weak definition in the app wins over an unresolved external symbol.
    let local = defined_symbols(macho);
    let mut stub_by_name: BTreeMap<&str, u64> = plan
        .resolved_imports
        .iter()
        .map(|r| (r.name.as_str(), r.stub_addr))
        .collect();
    if plan.resolved_imports.iter().any(|r| {
        r.name == swift_native_vwt::SYMBOL
            && r.known
            && swift_native_vwt::supports_library(r.library.as_deref())
    }) {
        let retain = *stub_by_name
            .get("_swift_retain")
            .ok_or(LoaderError::Data("Swift native VWT retain import missing"))?;
        let release = *stub_by_name
            .get("_swift_release")
            .ok_or(LoaderError::Data("Swift native VWT release import missing"))?;
        let table = swift_native_vwt::install(&mut memory, retain, release)?;
        memory.mark_native_swift_vwt(table);
        stub_by_name.insert(swift_native_vwt::SYMBOL, table);
        stubs.record_resolved_data_symbol(table, swift_native_vwt::SYMBOL);
    }
    // Builtin.UnknownObject, used by Swift/Objective-C interoperable classes,
    // is a single reference using the real unknown-object ARC entry points.
    if plan.resolved_imports.iter().any(|r| {
        r.name == swift_native_vwt::UNKNOWN_SYMBOL
            && r.known
            && swift_native_vwt::supports_library(r.library.as_deref())
    }) {
        let retain = *stub_by_name
            .get("_swift_unknownObjectRetain")
            .ok_or(LoaderError::Data(
                "Swift unknown object retain import missing",
            ))?;
        let release = *stub_by_name
            .get("_swift_unknownObjectRelease")
            .ok_or(LoaderError::Data(
                "Swift unknown object release import missing",
            ))?;
        let table = swift_native_vwt::install(&mut memory, retain, release)?;
        stub_by_name.insert(swift_native_vwt::UNKNOWN_SYMBOL, table);
        stubs.record_resolved_data_symbol(table, swift_native_vwt::UNKNOWN_SYMBOL);
    }
    if plan.resolved_imports.iter().any(|r| {
        r.name == swift_native_vwt::BRIDGE_SYMBOL
            && r.known
            && swift_native_vwt::supports_library(r.library.as_deref())
    }) {
        let retain = *stub_by_name
            .get("_swift_bridgeObjectRetain")
            .ok_or(LoaderError::Data("Swift bridge retain import missing"))?;
        let release = *stub_by_name
            .get("_swift_bridgeObjectRelease")
            .ok_or(LoaderError::Data("Swift bridge release import missing"))?;
        let table = swift_native_vwt::install(&mut memory, retain, release)?;
        stub_by_name.insert(swift_native_vwt::BRIDGE_SYMBOL, table);
        stubs.record_resolved_data_symbol(table, swift_native_vwt::BRIDGE_SYMBOL);
    }
    if plan.resolved_imports.iter().any(|r| {
        r.name == swift_native_vwt::RAW_SYMBOL
            && r.known
            && swift_native_vwt::supports_library(r.library.as_deref())
    }) {
        let table = swift_native_vwt::install_raw_pointer(&mut memory)?;
        stub_by_name.insert(swift_native_vwt::RAW_SYMBOL, table);
        stubs.record_resolved_data_symbol(table, swift_native_vwt::RAW_SYMBOL);
    }
    if plan.resolved_imports.iter().any(|r| {
        r.name == swift_string_vwt::THICK_FUNCTION_SYMBOL
            && r.known
            && swift_native_vwt::supports_library(r.library.as_deref())
    }) {
        let retain = *stub_by_name
            .get("_swift_retain")
            .ok_or(LoaderError::Data("thick closure retain import missing"))?;
        let release = *stub_by_name
            .get("_swift_release")
            .ok_or(LoaderError::Data("thick closure release import missing"))?;
        let table = swift_string_vwt::install_thick_function(&mut memory, retain, release)?;
        stub_by_name.insert(swift_string_vwt::THICK_FUNCTION_SYMBOL, table);
        stubs.record_resolved_data_symbol(table, swift_string_vwt::THICK_FUNCTION_SYMBOL);
    }
    let requested_core = |name: &str| {
        plan.resolved_imports.iter().any(|r| {
            r.name == name && r.known && swift_native_vwt::supports_library(r.library.as_deref())
        })
    };
    if requested_core(swift_void::METADATA) || requested_core(swift_void::VWT) {
        let (full, table) = swift_void::bind(&mut memory)?;
        for (name, addr) in [(swift_void::METADATA, full), (swift_void::VWT, table)] {
            stubs.record_resolved_data_symbol(addr, name);
            if requested_core(name) {
                stub_by_name.insert(name, addr);
            }
        }
        stubs.record_resolved_data_symbol(full + 8, "wineglass_swift_void_metadata_address_point");
    }
    if requested_core(swift_void::BUILTIN_I64) {
        let metadata = swift_pod::bind(&mut memory, "_$sSdN")?.ok_or(LoaderError::Data(
            "Builtin.Int64 value witnesses unavailable",
        ))?;
        let table = memory.read_u64(metadata - 8)?;
        stub_by_name.insert(swift_void::BUILTIN_I64, table);
        stubs.record_resolved_data_symbol(table, swift_void::BUILTIN_I64);
    }
    if requested_core(swift_void::EMPTY_SET) {
        let p = swift_void::empty_set(&mut memory)?;
        stub_by_name.insert(swift_void::EMPTY_SET, p);
        stubs.record_resolved_data_symbol(p, swift_void::EMPTY_SET);
    }
    if plan
        .resolved_imports
        .iter()
        .any(|r| r.known && swift_foundation_date::supports(&r.name, r.library.as_deref()))
    {
        let data = swift_foundation_date::bind(&mut memory)?;
        for (name, addr) in swift_foundation_date::SYMBOLS.into_iter().zip(data) {
            stubs.record_resolved_data_symbol(addr, name);
            if plan.resolved_imports.iter().any(|r| {
                r.name == name
                    && r.known
                    && swift_foundation_date::supports(name, r.library.as_deref())
            }) {
                stub_by_name.insert(name, addr);
            }
        }
    }
    if plan
        .resolved_imports
        .iter()
        .any(|r| r.known && swift_foundation_uuid::supports(&r.name, r.library.as_deref()))
    {
        let data = swift_foundation_uuid::bind(&mut memory)?;
        for (name, addr) in swift_foundation_uuid::SYMBOLS.into_iter().zip(data) {
            stubs.record_resolved_data_symbol(addr, name);
            if plan.resolved_imports.iter().any(|r| {
                r.name == name
                    && r.known
                    && swift_foundation_uuid::supports(name, r.library.as_deref())
            }) {
                stub_by_name.insert(name, addr);
            }
        }
    }
    if plan
        .resolved_imports
        .iter()
        .any(|r| r.known && swift_foundation_character_set::supports(&r.name, r.library.as_deref()))
    {
        let native_vwt = *stub_by_name
            .get(swift_native_vwt::SYMBOL)
            .ok_or(LoaderError::Data("CharacterSet native VWT missing"))?;
        let data = swift_foundation_character_set::bind(&mut memory, native_vwt)?;
        for (name, addr) in swift_foundation_character_set::SYMBOLS
            .into_iter()
            .zip(data)
        {
            // VWT is the shared native reference table; preserve its certified SDK identity.
            if name != swift_foundation_character_set::VWT {
                stubs.record_resolved_data_symbol(addr, name);
            }
            if plan.resolved_imports.iter().any(|r| {
                r.name == name
                    && r.known
                    && swift_foundation_character_set::supports(name, r.library.as_deref())
            }) {
                stub_by_name.insert(name, addr);
            }
        }
    }
    // Any's SDK data symbol names the full existential metadata record; guest
    // code adds one pointer word to reach the metadata address point.
    if plan.resolved_imports.iter().any(|r| {
        r.name == "_$sypN" && r.known && swift_native_vwt::supports_library(r.library.as_deref())
    }) {
        let metadata = wineglass_runtime::swift_existential::bind_inline_opaque(&mut memory, None)
            .ok_or(LoaderError::Data("no space for scoped Swift Any metadata"))?;
        let full = metadata - 8;
        stub_by_name.insert("_$sypN", full);
        stubs.record_resolved_data_symbol(full, "_$sypN");
    }
    // String is a frozen two-word value whose bridge bits use real ARC imports.
    if plan.resolved_imports.iter().any(|r| {
        r.name == swift_string_vwt::SYMBOL
            && r.known
            && swift_native_vwt::supports_library(r.library.as_deref())
    }) {
        let retain = *stub_by_name
            .get("_swift_bridgeObjectRetain")
            .ok_or(LoaderError::Data("Swift String retain import missing"))?;
        let release = *stub_by_name
            .get("_swift_bridgeObjectRelease")
            .ok_or(LoaderError::Data("Swift String release import missing"))?;
        let metadata = swift_string_vwt::bind(&mut memory, retain, release)?;
        stub_by_name.insert(swift_string_vwt::SYMBOL, metadata);
        stubs.record_resolved_data_symbol(metadata, swift_string_vwt::SYMBOL);
    }
    if model_string_hashable {
        let address = |name| {
            stub_by_name.get(name).copied().ok_or(LoaderError::Data(
                "Swift String conformance callback missing",
            ))
        };
        let metadata = address(swift_string_vwt::SYMBOL)?;
        let [eq, hv, hi, raw] = swift_string_hashable::CALLBACKS;
        let addresses = swift_string_hashable::bind(
            &mut memory,
            metadata,
            swift_string_hashable::Callables {
                equal_indirect: address(eq)?,
                hash_value: address(hv)?,
                hash_into: address(hi)?,
                raw_hash: address(raw)?,
            },
        )?;
        for (name, addr) in swift_string_hashable::DATA_SYMBOLS
            .into_iter()
            .zip(addresses)
        {
            // Every real data record has symbol identity, even when only some
            // of the records were explicitly imported by this image.
            stubs.record_resolved_data_symbol(addr, name);
            if plan.resolved_imports.iter().any(|r| {
                r.name == name
                    && r.known
                    && swift_native_vwt::supports_library(r.library.as_deref())
            }) {
                stub_by_name.insert(name, addr);
            }
        }
    }
    if model_any_hashable {
        let string = *stub_by_name
            .get(swift_string_vwt::SYMBOL)
            .ok_or(LoaderError::Data("AnyHashable String metadata missing"))?;
        let hash = plan
            .resolved_imports
            .iter()
            .find(|r| r.name == swift_string_hashable::HASHABLE_TABLE)
            .and_then(|r| stub_by_name.get(r.name.as_str()).copied())
            .ok_or(LoaderError::Data(
                "AnyHashable String Hashable witness missing",
            ))?;
        let mut callbacks = [0; 9];
        for (i, name) in swift_any_hashable::CALLBACKS.into_iter().enumerate() {
            callbacks[i] = *stub_by_name
                .get(name)
                .ok_or(LoaderError::Data("AnyHashable callback missing"))?;
        }
        let data = swift_any_hashable::bind(&mut memory, string, hash, callbacks)?;
        for (name, addr) in swift_any_hashable::SYMBOLS
            .into_iter()
            .chain([swift_any_hashable::BOX, swift_any_hashable::BOX_WITNESS])
            .zip(data)
        {
            stubs.record_resolved_data_symbol(addr, name);
            if plan.resolved_imports.iter().any(|r| {
                r.name == name
                    && r.known
                    && swift_native_vwt::supports_library(r.library.as_deref())
            }) {
                stub_by_name.insert(name, addr);
            }
        }
    }
    // Primitive Swift metadata uses separate data storage and guest value
    // witnesses. Bind every relocation to the same metadata address point;
    // unimplemented nominal reflection descriptors remain explicitly nil.
    for r in &plan.resolved_imports {
        if swift_pod::supports(&r.name, r.library.as_deref()) {
            if let Some(metadata) = swift_pod::bind(&mut memory, &r.name)? {
                stub_by_name.insert(r.name.as_str(), metadata);
                stubs.record_resolved_data_symbol(metadata, &r.name);
            }
        }
    }
    // Swift's empty dictionary is a read-only 72-byte immortal object, not
    // a function stub or a pointer-to-pointer. Its scalar storage fields are
    // useful before generic class metadata is supported. A null ISA makes
    // unsupported class dispatch fail rather than treating an adjacent stub
    // as a valid object. Mutation/generic metadata remain unsupported.
    if stub_by_name.contains_key("__swiftEmptyDictionarySingleton") {
        let base = memory
            .allocate_scratch(72)
            .ok_or(LoaderError::Data("no space for Swift empty dictionary"))?;
        for (off, value) in [
            (0, 0),
            (8, 0x80000004ffffffff),
            (16, 0),
            (24, 0),
            (32, 0),
            (40, 0),
            (48, 1),
            (56, 1),
            (64, 0xfffffffffffffffe),
        ] {
            memory.write_u64(base + off, value)?;
        }
        stub_by_name.insert("__swiftEmptyDictionarySingleton", base);
        stubs.record_resolved_data_symbol(base, "__swiftEmptyDictionarySingleton");
    }
    // A Darwin libc++ output string stream uses a virtual basic_ios base
    // and a stringbuf subobject. Data tables cannot share 16-byte stub slots.
    let vtt = "__ZTTNSt3__119basic_ostringstreamIcNS_11char_traitsIcEENS_9allocatorIcEEEE";
    let vtable = "__ZTVNSt3__119basic_ostringstreamIcNS_11char_traitsIcEENS_9allocatorIcEEEE";
    let buf = "__ZTVNSt3__115basic_stringbufIcNS_11char_traitsIcEENS_9allocatorIcEEEE";
    let write = "__ZNSt3__115basic_streambufIcNS_11char_traitsIcEEE6xsputnEPKcl";
    if stub_by_name.contains_key(vtt) && stub_by_name.contains_key(buf) {
        if let (Some(base), Some(&writer)) = (memory.allocate_scratch(512), stub_by_name.get(write))
        {
            let table = base + 64;
            let buffer = base + 256;
            memory.write_u64(table, 112)?;
            memory.write_u64(base, table + 24)?;
            memory.write_u64(base + 8, table + 24)?;
            memory.write_u64(base + 16, table + 64)?;
            memory.write_u64(base + 24, table + 64)?;
            memory.write_u64(buffer + 16 + 96, writer)?;
            stub_by_name.insert(vtt, base);
            stub_by_name.insert(vtable, table);
            stub_by_name.insert(buf, buffer);
        }
    }
    // stringstream has an additional output subobject at +16. The
    // virtual basic_ios subobject is shared by the two stream bases.
    for (vtt, vtable, ios, dual) in [
        (
            "__ZTTNSt3__118basic_stringstreamIcNS_11char_traitsIcEENS_9allocatorIcEEEE",
            "__ZTVNSt3__118basic_stringstreamIcNS_11char_traitsIcEENS_9allocatorIcEEEE",
            128,
            true,
        ),
        (
            "__ZTTNSt3__119basic_istringstreamIcNS_11char_traitsIcEENS_9allocatorIcEEEE",
            "__ZTVNSt3__119basic_istringstreamIcNS_11char_traitsIcEENS_9allocatorIcEEEE",
            120,
            false,
        ),
    ] {
        if !stub_by_name.contains_key(vtt) {
            continue;
        }
        if let Some(base) = memory.allocate_scratch(256) {
            let table = base + 80;
            memory.write_u64(table, ios)?;
            let primary = table + 24;
            let secondary = table + 64;
            let common = if dual { table + 104 } else { secondary };
            if dual {
                memory.write_u64(secondary - 24, ios - 16)?;
            }
            let slots = if dual {
                vec![
                    primary, primary, primary, common, secondary, common, common, secondary,
                    common, secondary,
                ]
            } else {
                vec![primary, primary, common, common]
            };
            for (i, pointer) in slots.into_iter().enumerate() {
                memory.write_u64(base + 8 * i as u64, pointer)?;
            }
            stub_by_name.insert(vtt, base);
            stub_by_name.insert(vtable, table);
        }
    }
    for imp in &macho.imports {
        if matches!(
            imp.kind,
            ImportKind::Bind | ImportKind::LazyBind | ImportKind::WeakBind | ImportKind::Indirect
        ) {
            if let (Some(slot), Some(stub)) = (
                imp.slot_vmaddr,
                local
                    .get(imp.name.as_str())
                    .or_else(|| stub_by_name.get(imp.name.as_str())),
            ) {
                let _ = memory.write_u64(slot, stub.wrapping_add_signed(imp.addend));
            }
        }
    }

    // CPU state: LC_MAIN convention (argc, argv, envp, apple).
    let mut cpu = CpuState::new(plan.entry_point, STACK_TOP - 0x1000);
    cpu.x[0] = 1; // argc
                  // argv strings at top of stack; argv[0] = "app", argv[1] = NULL.
    let argv0_addr = STACK_TOP - 0x800;
    memory.write_bytes(argv0_addr, b"app\0")?;
    let argv_ptr_addr = STACK_TOP - 0x810;
    memory.write_u64(argv_ptr_addr, argv0_addr)?;
    memory.write_u64(argv_ptr_addr + 8, 0)?;
    cpu.x[1] = argv_ptr_addr;
    cpu.x[2] = 0; // envp NULL
    cpu.x[3] = 0; // apple NULL
    cpu.x[30] = EXIT_SENTINEL; // `ret` from main exits the process

    let bootstrap = stub_by_name.get("__tlv_bootstrap").copied();
    let marker_imports = Machine::OPEN_GLES_DIAGNOSTIC_MARKERS
        .into_iter()
        .filter_map(|name| {
            Some((
                *stub_by_name.get(name)?,
                macho.verified_eager_function_library(name)?,
            ))
        })
        .collect::<Vec<_>>();
    let mut machine = Machine::new(cpu, memory, stubs, plan.resolved_imports);
    machine.set_main_stack_bounds(STACK_TOP, STACK_SIZE);
    for (addr, library) in marker_imports {
        machine.certify_opengles_diagnostic_marker(addr, library);
    }
    // Each mapped Mach-O image has its own image-relative compact tables.
    // A linked engine may supply a second __TEXT; never mix the two.
    for seg in macho
        .segments
        .iter()
        .filter(|s| s.name == "__TEXT" && s.initprot & 4 != 0)
    {
        let Some(end) = seg.vmaddr.checked_add(seg.vmsize) else {
            continue;
        };
        let within = |s: &&wineglass_macho::Section| {
            s.segname == "__TEXT"
                && s.addr >= seg.vmaddr
                && s.size != 0
                && s.addr.checked_add(s.size).is_some_and(|e| e <= end)
        };
        let interval = |s: &wineglass_macho::Section| s.addr..s.addr + s.size;
        let section = |name: &str| {
            macho
                .sections
                .iter()
                .filter(within)
                .find(|s| s.name == name)
                .map(interval)
        };
        if let (Some(info), Some(lsda)) = (section("__unwind_info"), section("__gcc_except_tab")) {
            let code = macho
                .sections
                .iter()
                .filter(within)
                .filter(|s| s.flags & 0x8000_0000 != 0 || s.flags & 0x400 != 0)
                .map(interval)
                .collect();
            machine.register_cxx_unwind_image(seg.vmaddr, code, info, lsda);
        }
    }
    tlv::configure(macho, &mut machine, bootstrap)?;
    Ok(machine)
}

/// Run S_MOD_INIT_FUNC_POINTERS and S_INIT_FUNC_OFFSETS in image order after binding and before main.
pub fn initialize(
    macho: &MachO,
    machine: &mut Machine,
) -> std::result::Result<(), wineglass_runtime::ExecError> {
    let args = [machine.cpu.x[0], machine.cpu.x[1], machine.cpu.x[2], 0, 0];
    for section in &macho.sections {
        let stride = match section.flags & 0xff {
            9 => 8,
            0x16 => 4,
            _ => continue,
        };
        let count = section.size / stride;
        for i in 0..count {
            let slot = section.addr.wrapping_add(i * stride);
            let addr = if stride == 4 {
                let base = macho
                    .segments
                    .iter()
                    .filter(|seg| seg.name == "__TEXT" && seg.vmaddr <= section.addr)
                    .max_by_key(|seg| seg.vmaddr)
                    .map_or(0, |seg| seg.vmaddr);
                base.wrapping_add(machine.memory.read_u32(slot)? as u64)
            } else {
                machine.memory.read_u64(slot)?
            };
            eprintln!(
                "[wineglass:loader] initializer {}/{count} at {addr:#x}",
                i + 1
            );
            // Initializers need no diagnostic snapshot; preserve the real call and its limits.
            machine.call_guest_callback(addr, &args, &[], 1_000_000)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use wineglass_macho::parse;

    fn fixture() -> Vec<u8> {
        std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/hello.macho"
        ))
        .expect("fixtures/hello.macho (build via fixtures/build_hello.sh)")
    }

    #[test]
    fn plan_for_hello_fixture() {
        let data = fixture();
        let m = parse(&data).unwrap();
        let stubs = StubRegistry::with_builtins();
        let plan = build_plan(&m, &stubs).unwrap();
        assert!(plan.entry_point != 0);
        assert!(
            plan.resolved_imports.iter().any(|r| r.name == "_write"),
            "{:?}",
            plan.resolved_imports
        );
        // _write resolves via the "write" builtin alias.
        let w = plan
            .resolved_imports
            .iter()
            .find(|r| r.name == "_write")
            .unwrap();
        assert!(w.known, "_write should resolve via the write builtin alias");
    }

    #[test]
    fn mach_task_self_data_binding_is_readable_and_used_by_semaphore_create() {
        let data = fixture();
        let mut macho = parse(&data).unwrap();
        let slot = macho
            .segments
            .iter()
            .find(|seg| seg.name != "__PAGEZERO" && seg.vmsize >= 32)
            .unwrap()
            .vmaddr;
        macho.imports.push(wineglass_macho::Import {
            name: "_mach_task_self_".into(),
            library_ordinal: 0,
            kind: ImportKind::Bind,
            slot_vmaddr: Some(slot),
            addend: 0,
        });
        macho.imports.push(wineglass_macho::Import {
            name: "_semaphore_create".into(),
            library_ordinal: 0,
            kind: ImportKind::UndefinedSymbol,
            slot_vmaddr: None,
            addend: 0,
        });
        let stubs = StubRegistry::with_builtins();
        let plan = build_plan(&macho, &stubs).unwrap();
        assert!(!stubs.has_handler("_mach_task_self_"));
        assert!(!plan
            .missing_imports
            .iter()
            .any(|name| name == "_mach_task_self_"));
        let create = plan
            .resolved_imports
            .iter()
            .find(|import| import.name == "_semaphore_create")
            .unwrap()
            .stub_addr;
        let mut m = load(&macho, &data, stubs).unwrap();
        let guest_data = m.memory.read_u64(slot).unwrap();
        let task = m.memory.read_u32(guest_data).unwrap();
        assert_ne!(task, 0);
        let out = slot + 8;
        assert_eq!(
            m.call_guest(create, &[u64::from(task), out, 0, 0], &[], 64)
                .unwrap()
                .exit_code,
            0
        );
        assert_ne!(m.memory.read_u32(out).unwrap(), 0);
    }

    #[test]
    fn swift_native_reference_witness_import_uses_real_arc_functions() {
        use std::sync::{Arc, Mutex};
        use wineglass_runtime::stubs::{stub_handler, StubOutcome};
        let data = fixture();
        let mut macho = parse(&data).unwrap();
        let slot = macho
            .segments
            .iter()
            .find(|seg| seg.name != "__PAGEZERO" && seg.vmsize >= 32)
            .unwrap()
            .vmaddr;
        macho.libraries.push("@rpath/libswiftCore.dylib".into());
        assert!(swift_native_vwt::supports_library(Some(
            swift_native_vwt::LIBRARY
        )));
        assert!(!swift_native_vwt::supports_library(Some(
            "/unrelated/libswiftCore.dylib"
        )));
        let ordinal = macho.libraries.len() as i64;
        for (off, name) in [
            (0, swift_native_vwt::SYMBOL),
            (8, swift_native_vwt::SYMBOL),
            (16, "_swift_retain"),
            (24, "_swift_release"),
        ] {
            macho.imports.push(wineglass_macho::Import {
                name: name.into(),
                library_ordinal: ordinal,
                kind: ImportKind::Bind,
                slot_vmaddr: Some(slot + off),
                addend: 0,
            });
        }
        let trace = Arc::new(Mutex::new(Vec::<(&'static str, u64)>::new()));
        let mut stubs = StubRegistry::with_builtins();
        for (name, op) in [("swift_retain", "retain"), ("swift_release", "release")] {
            let trace = trace.clone();
            stubs.register(
                name,
                stub_handler(move |a, _, _| {
                    trace.lock().unwrap().push((op, a.args[0]));
                    StubOutcome::Return(if op == "retain" { a.args[0] } else { 0 })
                }),
            );
        }
        let plan = build_plan(&macho, &stubs).unwrap();
        assert!(!plan
            .missing_imports
            .iter()
            .any(|name| name == swift_native_vwt::SYMBOL));
        let retain = plan
            .resolved_imports
            .iter()
            .find(|r| r.name == "_swift_retain")
            .unwrap()
            .stub_addr;
        let release = plan
            .resolved_imports
            .iter()
            .find(|r| r.name == "_swift_release")
            .unwrap()
            .stub_addr;
        let mut m = load(&macho, &data, stubs).unwrap();
        let vwt = m.memory.read_u64(slot).unwrap();
        assert_eq!(m.memory.read_u64(slot + 8).unwrap(), vwt);
        assert!(vwt < STUB_REGION_BASE && m.memory.is_mapped(vwt, 88));
        assert_eq!(m.memory.read_u64(slot + 16).unwrap(), retain);
        assert_eq!(m.memory.read_u64(slot + 24).unwrap(), release);
        assert_eq!(m.memory.read_u64(retain).unwrap(), 0);
        assert_eq!(m.memory.read_u64(release).unwrap(), 0);
        assert_eq!(m.memory.read_u64(vwt + 0x40).unwrap(), 8);
        assert_eq!(m.memory.read_u64(vwt + 0x48).unwrap(), 8);
        assert_eq!(m.memory.read_u32(vwt + 0x50).unwrap(), 0x10007);
        assert_eq!(m.memory.read_u32(vwt + 0x54).unwrap(), 1);
        let fp = (0..8)
            .map(|i| m.memory.read_u64(vwt + i * 8).unwrap())
            .collect::<Vec<_>>();
        let dest = 0x21000000;
        let src = dest + 0x100;
        m.memory.map_region(dest, 0x1000);
        let obj = 0x30004a00;
        let old = 0x30004900;
        m.memory.write_u64(src, obj).unwrap();
        m.memory.write_u64(src + 8, 0xdead).unwrap();
        m.memory.write_u64(dest + 8, 0xbeef).unwrap();
        assert_eq!(
            m.call_guest(fp[0], &[dest, src, 0], &[], 128)
                .unwrap()
                .exit_code,
            dest as i64
        );
        assert_eq!(m.memory.read_u64(dest).unwrap(), obj);
        assert_eq!(m.memory.read_u64(dest + 8).unwrap(), 0xbeef); // only one-word value, not entire buffer
        m.memory.write_u64(dest, old).unwrap();
        assert_eq!(
            m.call_guest(fp[3], &[dest, src, 0], &[], 128)
                .unwrap()
                .exit_code,
            dest as i64
        );
        assert_eq!(m.memory.read_u64(dest).unwrap(), obj);
        m.call_guest(fp[1], &[dest, 0], &[], 128).unwrap();
        assert_eq!(
            *trace.lock().unwrap(),
            vec![
                ("retain", obj),
                ("retain", obj),
                ("release", old),
                ("release", obj)
            ]
        );
        trace.lock().unwrap().clear();
        m.call_guest(fp[4], &[dest, src, 0], &[], 128).unwrap();
        assert_eq!(m.memory.read_u64(dest).unwrap(), obj);
        assert!(trace.lock().unwrap().is_empty());
        m.memory.write_u64(dest, old).unwrap();
        m.call_guest(fp[5], &[dest, src, 0], &[], 128).unwrap();
        assert_eq!(*trace.lock().unwrap(), vec![("release", old)]);
        assert_eq!(m.memory.read_u64(dest).unwrap(), obj);
        assert_eq!(
            m.call_guest(fp[6], &[dest, 1, 0], &[], 64)
                .unwrap()
                .exit_code,
            0
        );
        m.call_guest(fp[7], &[dest, 1, 1, 0], &[], 64).unwrap();
        assert_eq!(m.memory.read_u64(dest).unwrap(), 0);
        assert_eq!(
            m.call_guest(fp[6], &[dest, 1, 0], &[], 64)
                .unwrap()
                .exit_code,
            1
        );
        assert!(m.call_guest(fp[6], &[dest, 2, 0], &[], 64).is_err());
    }

    #[test]
    fn swift_raw_and_bridge_pointer_witnesses_are_separate_and_correct() {
        use std::sync::{Arc, Mutex};
        use wineglass_runtime::stubs::{stub_handler, StubOutcome};
        let data = fixture();
        let mut macho = parse(&data).unwrap();
        let slot = macho
            .segments
            .iter()
            .find(|seg| seg.name != "__PAGEZERO" && seg.vmsize >= 32)
            .unwrap()
            .vmaddr;
        macho.libraries.push("@rpath/libswiftCore.dylib".into());
        let ordinal = macho.libraries.len() as i64;
        for (off, name) in [
            (0, swift_native_vwt::RAW_SYMBOL),
            (8, swift_native_vwt::BRIDGE_SYMBOL),
            (16, "_swift_bridgeObjectRetain"),
            (24, "_swift_bridgeObjectRelease"),
        ] {
            macho.imports.push(wineglass_macho::Import {
                name: name.into(),
                library_ordinal: ordinal,
                kind: ImportKind::Bind,
                slot_vmaddr: Some(slot + off),
                addend: 0,
            });
        }
        let trace = Arc::new(Mutex::new(Vec::new()));
        let mut stubs = StubRegistry::with_builtins();
        for (name, retain) in [
            ("swift_bridgeObjectRetain", true),
            ("swift_bridgeObjectRelease", false),
        ] {
            let trace = trace.clone();
            stubs.register(
                name,
                stub_handler(move |a, _, _| {
                    trace.lock().unwrap().push((retain, a.args[0]));
                    StubOutcome::Return(if retain { a.args[0] } else { 0 })
                }),
            );
        }
        let mut m = load(&macho, &data, stubs).unwrap();
        let raw = m.memory.read_u64(slot).unwrap();
        let bridge = m.memory.read_u64(slot + 8).unwrap();
        assert_ne!(raw, bridge);
        assert_eq!(
            m.stubs.resolved_symbol_name(raw),
            Some(swift_native_vwt::RAW_SYMBOL)
        );
        assert_eq!(
            m.stubs.resolved_symbol_name(bridge),
            Some(swift_native_vwt::BRIDGE_SYMBOL)
        );
        assert_eq!(m.memory.read_u32(raw + 0x50).unwrap(), 7);
        assert_eq!(m.memory.read_u32(bridge + 0x50).unwrap(), 0x10007);
        let src = 0x21000000;
        let dst = src + 0x100;
        m.memory.map_region(src, 0x1000);
        let value = 0xfedcba9876543210;
        m.memory.write_u64(src, value).unwrap();
        let raw_copy = m.memory.read_u64(raw + 16).unwrap();
        let bridge_copy = m.memory.read_u64(bridge + 16).unwrap();
        let bridge_destroy = m.memory.read_u64(bridge + 8).unwrap();
        m.call_guest(raw_copy, &[dst, src, 0], &[], 128).unwrap();
        assert_eq!(m.memory.read_u64(dst).unwrap(), value);
        assert!(trace.lock().unwrap().is_empty());
        m.call_guest(bridge_copy, &[dst, src, 0], &[], 128).unwrap();
        m.call_guest(bridge_destroy, &[dst, 0], &[], 128).unwrap();
        assert_eq!(*trace.lock().unwrap(), vec![(true, value), (false, value)]);
    }

    #[test]
    fn swift_string_metadata_binds_stable_address_and_executes_arc_value_witnesses() {
        use std::sync::{Arc, Mutex};
        use wineglass_runtime::stubs::{stub_handler, StubOutcome};
        let data = fixture();
        let mut macho = parse(&data).unwrap();
        let slot = macho
            .segments
            .iter()
            .find(|seg| seg.name != "__PAGEZERO" && seg.vmsize >= 32)
            .unwrap()
            .vmaddr;
        macho.libraries.push("@rpath/libswiftCore.dylib".into());
        let ordinal = macho.libraries.len() as i64;
        for (off, name) in [
            (0, swift_string_vwt::SYMBOL),
            (8, swift_string_vwt::SYMBOL),
            (16, "_swift_bridgeObjectRetain"),
            (24, "_swift_bridgeObjectRelease"),
        ] {
            macho.imports.push(wineglass_macho::Import {
                name: name.into(),
                library_ordinal: ordinal,
                kind: ImportKind::Bind,
                slot_vmaddr: Some(slot + off),
                addend: 0,
            });
        }
        let trace = Arc::new(Mutex::new(Vec::<(bool, u64)>::new()));
        let mut stubs = StubRegistry::with_builtins();
        for (name, retain) in [
            ("swift_bridgeObjectRetain", true),
            ("swift_bridgeObjectRelease", false),
        ] {
            let trace = trace.clone();
            stubs.register(
                name,
                stub_handler(move |a, _, _| {
                    trace.lock().unwrap().push((retain, a.args[0]));
                    // Preserve original tagged value even if ARC's return differs.
                    StubOutcome::Return(0)
                }),
            );
        }
        let plan = build_plan(&macho, &stubs).unwrap();
        assert!(!plan
            .missing_imports
            .iter()
            .any(|s| s == swift_string_vwt::SYMBOL));
        let mut m = load(&macho, &data, stubs).unwrap();
        let meta = m.memory.read_u64(slot).unwrap();
        assert_eq!(m.memory.read_u64(slot + 8).unwrap(), meta);
        assert_eq!(
            m.stubs.resolved_symbol_name(meta),
            Some(swift_string_vwt::SYMBOL)
        );
        assert_eq!(m.memory.read_u64(meta).unwrap(), 0x200);
        assert_eq!(m.memory.read_u64(meta + 8).unwrap(), 0);
        let vwt = m.memory.read_u64(meta - 8).unwrap();
        assert_eq!(m.memory.read_u64(vwt + 0x40).unwrap(), 16);
        assert_eq!(m.memory.read_u64(vwt + 0x48).unwrap(), 16);
        assert_eq!(m.memory.read_u32(vwt + 0x50).unwrap(), 0x10007);
        assert_eq!(m.memory.read_u32(vwt + 0x54).unwrap(), 1);
        let fp = (0..8)
            .map(|i| m.memory.read_u64(vwt + i * 8).unwrap())
            .collect::<Vec<_>>();
        let src = 0x21000000;
        let dst = src + 0x100;
        m.memory.map_region(src, 0x1000);
        let count = 0x0123456789abcdef;
        let tagged = 0xe300000000636261;
        let old = 0x30004a00;
        m.memory.write_u64(src, count).unwrap();
        m.memory.write_u64(src + 8, tagged).unwrap();
        m.memory.write_u64(dst + 16, 0xfeedface).unwrap();
        for index in [0, 2] {
            assert_eq!(
                m.call_guest(fp[index], &[dst, src, meta], &[], 128)
                    .unwrap()
                    .exit_code,
                dst as i64
            );
            assert_eq!(m.memory.read_u64(dst).unwrap(), count);
            assert_eq!(m.memory.read_u64(dst + 8).unwrap(), tagged);
        }
        m.memory.write_u64(dst + 8, old).unwrap();
        assert_eq!(
            m.call_guest(fp[3], &[dst, src, meta], &[], 128)
                .unwrap()
                .exit_code,
            dst as i64
        );
        m.call_guest(fp[1], &[dst, meta], &[], 128).unwrap();
        assert_eq!(
            *trace.lock().unwrap(),
            vec![
                (true, tagged),
                (true, tagged),
                (true, tagged),
                (false, old),
                (false, tagged)
            ]
        );
        trace.lock().unwrap().clear();
        m.call_guest(fp[4], &[dst, src, meta], &[], 128).unwrap();
        assert!(trace.lock().unwrap().is_empty());
        m.memory.write_u64(dst + 8, old).unwrap();
        assert_eq!(
            m.call_guest(fp[5], &[dst, src, meta], &[], 128)
                .unwrap()
                .exit_code,
            dst as i64
        );
        m.call_guest(fp[5], &[dst, dst, meta], &[], 128).unwrap();
        assert_eq!(*trace.lock().unwrap(), vec![(false, old)]);
        assert_eq!(m.memory.read_u64(dst).unwrap(), count);
        assert_eq!(m.memory.read_u64(dst + 8).unwrap(), tagged);
        assert_eq!(
            m.call_guest(fp[6], &[dst, 1, meta], &[], 64)
                .unwrap()
                .exit_code,
            0
        );
        m.call_guest(fp[7], &[dst, 0, 1, meta], &[], 64).unwrap();
        assert_eq!(m.memory.read_u64(dst + 8).unwrap(), tagged);
        m.call_guest(fp[7], &[dst, 1, 1, meta], &[], 64).unwrap();
        assert_eq!(m.memory.read_u64(dst).unwrap(), 0);
        assert_eq!(m.memory.read_u64(dst + 8).unwrap(), 0);
        assert_eq!(
            m.call_guest(fp[6], &[dst, 1, meta], &[], 64)
                .unwrap()
                .exit_code,
            1
        );
        assert_eq!(
            m.call_guest(fp[6], &[dst, 0, meta], &[], 64)
                .unwrap()
                .exit_code,
            0
        );
        assert_eq!(m.memory.read_u64(dst + 16).unwrap(), 0xfeedface);
        assert!(m.call_guest(fp[6], &[dst, 2, meta], &[], 64).is_err());
    }

    #[test]
    fn swift_string_protocol_tables_bind_complete_descriptors_and_execute_all_witnesses() {
        use std::sync::{Arc, Mutex};
        use swift_string_hashable as h;
        use wineglass_runtime::stubs::{stub_handler, StubOutcome};
        let data = fixture();
        let mut macho = parse(&data).unwrap();
        let slot = macho
            .segments
            .iter()
            .find(|seg| seg.name != "__PAGEZERO" && seg.vmsize >= 80)
            .unwrap()
            .vmaddr;
        macho.libraries.push("@rpath/libswiftCore.dylib".into());
        let ordinal = macho.libraries.len() as i64;
        let actual = [
            swift_string_vwt::SYMBOL,
            "_swift_bridgeObjectRetain",
            "_swift_bridgeObjectRelease",
            h::EQUATABLE_PROTOCOL,
            h::HASHABLE_PROTOCOL,
            h::NOMINAL,
            h::EQUATABLE_CONFORMANCE,
            h::HASHABLE_CONFORMANCE,
            h::EQUATABLE_TABLE,
            h::HASHABLE_TABLE,
        ];
        for (i, name) in actual.into_iter().enumerate() {
            macho.imports.push(wineglass_macho::Import {
                name: name.into(),
                library_ordinal: ordinal,
                kind: ImportKind::Bind,
                slot_vmaddr: Some(slot + 8 * i as u64),
                addend: 0,
            });
        }
        let trace = Arc::new(Mutex::new(Vec::<(usize, [u64; 3])>::new()));
        let mut partial = StubRegistry::with_builtins();
        let mut stubs = StubRegistry::with_builtins();
        for name in ["_swift_bridgeObjectRetain", "_swift_bridgeObjectRelease"] {
            partial.register(name, stub_handler(|a, _, _| StubOutcome::Return(a.args[0])));
            stubs.register(name, stub_handler(|a, _, _| StubOutcome::Return(a.args[0])));
        }
        for (i, name) in h::CALLBACKS.into_iter().enumerate() {
            if i != 3 {
                partial.register(name, stub_handler(|_, _, _| StubOutcome::Return(0)));
            }
            let trace = trace.clone();
            stubs.register(
                name,
                stub_handler(move |a, _, _| {
                    trace
                        .lock()
                        .unwrap()
                        .push((i, [a.args[0], a.args[1], a.args[2]]));
                    StubOutcome::Return(100 + i as u64)
                }),
            );
        }
        let incomplete = build_plan(&macho, &partial).unwrap();
        assert!(h::DATA_SYMBOLS
            .iter()
            .all(|n| incomplete.missing_imports.iter().any(|s| s == *n)));
        let plan = build_plan(&macho, &stubs).unwrap();
        assert!(h::DATA_SYMBOLS
            .iter()
            .all(|n| !plan.missing_imports.iter().any(|s| s == *n)));
        assert!(h::CALLBACKS
            .iter()
            .all(|n| !plan.resolved_imports.iter().any(|r| r.name == *n)));
        let mut m = load(&macho, &data, stubs).unwrap();
        let meta = m.memory.read_u64(slot).unwrap();
        let addr = (3..10)
            .map(|i| m.memory.read_u64(slot + 8 * i).unwrap())
            .collect::<Vec<_>>();
        let [eqp, hp, nom, eqc, hc, eq, hash]: [u64; 7] = addr.try_into().unwrap();
        for (name, p) in h::DATA_SYMBOLS
            .into_iter()
            .zip([eqp, hp, nom, eqc, hc, eq, hash])
        {
            assert_eq!(m.stubs.resolved_symbol_name(p), Some(name));
        }
        let rel = |mem: &GuestMemory, field: u64| {
            field
                .checked_add_signed(mem.read_u32(field).unwrap() as i32 as i64)
                .unwrap()
        };
        assert_eq!(m.memory.read_u64(meta + 8).unwrap(), nom);
        assert_eq!(m.memory.read_u32(nom + 16).unwrap(), 0); // absent field reflection
        assert_eq!(
            m.memory.read_cstring(rel(&m.memory, nom + 8), 32).unwrap(),
            "String"
        );
        let module = rel(&m.memory, nom + 4);
        assert_eq!(
            m.memory
                .read_cstring(rel(&m.memory, module + 8), 32)
                .unwrap(),
            "Swift"
        );
        assert_eq!(m.memory.read_u32(eqp + 16).unwrap(), 1);
        assert_eq!(m.memory.read_u32(hp + 12).unwrap(), 1);
        assert_eq!(m.memory.read_u32(hp + 16).unwrap(), 4);
        assert_eq!(rel(&m.memory, hp + 32), eqp);
        assert_eq!(
            m.memory.read_cstring(rel(&m.memory, hp + 28), 8).unwrap(),
            "x"
        );
        assert_eq!(rel(&m.memory, eqc), eqp);
        assert_eq!(rel(&m.memory, hc), hp);
        assert_eq!(rel(&m.memory, hc + 4), nom);
        assert_eq!(rel(&m.memory, hc + 8), hash);
        assert_eq!(m.memory.read_u64(eq).unwrap(), eqc);
        assert_eq!(m.memory.read_u64(hash).unwrap(), hc);
        assert_eq!(m.memory.read_u64(hash + 8).unwrap(), eq);
        assert_eq!(
            m.call_guest(rel(&m.memory, nom + 12), &[0], &[], 64)
                .unwrap()
                .exit_code,
            meta as i64
        );
        let src = 0x21000000;
        let dst = src + 0x100;
        let wrapper = src + 0x200;
        m.memory.map_region(src, 0x1000);
        let w0 = 0x0123456789abcdef;
        let w1 = 0xf300000000636261;
        m.memory.write_u64(src, w0).unwrap();
        m.memory.write_u64(src + 8, w1).unwrap();
        let eqfn = m.memory.read_u64(eq + 8).unwrap();
        assert_eq!(
            m.call_guest(eqfn, &[src, dst], &[], 64).unwrap().exit_code,
            100
        );
        // Call each instance witness as a genuine guest Swift call: x20 is
        // the indirect Self argument; x0 is the explicit hasher/seed.
        for (i, word) in [0xaa0003f4u32, 0xaa0103e0, 0x58000050, 0xd61f0200]
            .into_iter()
            .enumerate()
        {
            m.memory.write_u32(wrapper + i as u64 * 4, word).unwrap();
        }
        for (index, explicit) in [(1usize, 0), (2, dst), (3, 0x1234)] {
            let target = m.memory.read_u64(hash + 8 * (index as u64 + 1)).unwrap();
            m.memory.write_u64(wrapper + 16, target).unwrap();
            assert_eq!(
                m.call_guest(wrapper, &[src, explicit], &[], 64)
                    .unwrap()
                    .exit_code,
                100 + index as i64
            );
        }
        let t = trace.lock().unwrap();
        assert_eq!(t.len(), 4);
        assert_eq!(t[0].0, 0);
        assert_eq!(&t[0].1[..2], &[src, dst]);
        assert_eq!(t[1].0, 1);
        assert_eq!(&t[1].1[..2], &[w0, w1]);
        assert_eq!(t[2], (2, [dst, w0, w1]));
        assert_eq!(t[3], (3, [0x1234, w0, w1]));
    }

    #[test]
    fn swift_date_closure_void_i64_and_empty_set_bind_real_layouts_and_witnesses() {
        use std::sync::{Arc, Mutex};
        use wineglass_runtime::stubs::{stub_handler, StubOutcome};
        let data = fixture();
        let mut macho = parse(&data).unwrap();
        let slot = macho
            .segments
            .iter()
            .find(|seg| seg.name != "__PAGEZERO" && seg.vmsize >= 72)
            .unwrap()
            .vmaddr;
        macho.libraries.push("@rpath/libswiftCore.dylib".into());
        let core = macho.libraries.len() as i64;
        macho
            .libraries
            .push("/usr/lib/swift/libswiftFoundation.dylib".into());
        let foundation = macho.libraries.len() as i64;
        for (i, (name, ordinal)) in [
            ("_swift_retain", core),
            ("_swift_release", core),
            (swift_string_vwt::THICK_FUNCTION_SYMBOL, core),
            (swift_void::BUILTIN_I64, core),
            (swift_void::METADATA, core),
            (swift_void::VWT, core),
            (swift_void::EMPTY_SET, core),
            (swift_foundation_date::ACCESSOR, foundation),
            (swift_foundation_date::NOMINAL, foundation),
        ]
        .into_iter()
        .enumerate()
        {
            macho.imports.push(wineglass_macho::Import {
                name: name.into(),
                library_ordinal: ordinal,
                kind: ImportKind::Bind,
                slot_vmaddr: Some(slot + i as u64 * 8),
                addend: 0,
            });
        }
        let trace = Arc::new(Mutex::new(Vec::new()));
        let mut stubs = StubRegistry::with_builtins();
        for (name, retain) in [("swift_retain", true), ("swift_release", false)] {
            let trace = trace.clone();
            stubs.register(
                name,
                stub_handler(move |a, _, _| {
                    trace.lock().unwrap().push((retain, a.args[0]));
                    StubOutcome::Return(a.args[0])
                }),
            );
        }
        let mut m = load(&macho, &data, stubs).unwrap();
        let read = |mem: &GuestMemory, i: u64| mem.read_u64(slot + 8 * i).unwrap();
        let (thick, i64w, voidfull, voidw, set, date, nom) = (
            read(&m.memory, 2),
            read(&m.memory, 3),
            read(&m.memory, 4),
            read(&m.memory, 5),
            read(&m.memory, 6),
            read(&m.memory, 7),
            read(&m.memory, 8),
        );
        assert_eq!(
            m.stubs.resolved_symbol_name(thick),
            Some(swift_string_vwt::THICK_FUNCTION_SYMBOL)
        );
        assert_eq!(m.memory.read_u64(thick + 64).unwrap(), 16);
        assert_eq!(m.memory.read_u32(thick + 80).unwrap(), 0x10007);
        assert_eq!(m.memory.read_u64(i64w + 64).unwrap(), 8);
        assert_eq!(m.memory.read_u64(i64w + 72).unwrap(), 8);
        assert_eq!(m.memory.read_u32(i64w + 80).unwrap(), 7);
        assert_eq!(m.memory.read_u64(voidfull).unwrap(), voidw);
        assert!(m.memory.is_empty_tuple_metadata(voidfull + 8));
        assert_eq!(m.memory.read_u64(voidw + 64).unwrap(), 0);
        assert_eq!(m.memory.read_u64(voidw + 72).unwrap(), 1);
        for (off, v) in [
            (8, 0x80000004ffffffff),
            (16, 0),
            (24, 0),
            (32, 0),
            (40, 0),
            (48, 1),
            (56, !1u64),
        ] {
            assert_eq!(m.memory.read_u64(set + off).unwrap(), v);
        }
        assert_eq!(
            m.stubs.resolved_symbol_name(set),
            Some(swift_void::EMPTY_SET)
        );
        let src = 0x21000000;
        let dst = src + 0x100;
        let wrapper = src + 0x200;
        let response = src + 0x300;
        m.memory.map_region(src, 0x1000);
        // Date resilient MetadataResponse x0+x1: actual guest wrapper stores
        // both results, and caller can inspect the real scalar layout.
        for (i, w) in [
            0xa9bf7bf3u32,
            0xaa0103f3,
            0x580000d0,
            0xd63f0200,
            0xa9000660,
            0xa8c17bf3,
            0xd65f03c0,
            0xd503201f,
        ]
        .into_iter()
        .enumerate()
        {
            m.memory.write_u32(wrapper + i as u64 * 4, w).unwrap();
        }
        m.memory.write_u64(wrapper + 32, date).unwrap();
        m.call_guest(wrapper, &[0x13f, response], &[], 128).unwrap();
        let dm = m.memory.read_u64(response).unwrap();
        assert_eq!(m.memory.read_u64(response + 8).unwrap(), 0);
        m.call_guest(wrapper, &[0, response], &[], 128).unwrap();
        assert_eq!(m.memory.read_u64(response).unwrap(), dm);
        assert_eq!(m.memory.read_u64(response + 8).unwrap(), 0);
        assert_eq!(m.memory.read_u64(dm).unwrap(), 0x200);
        assert_eq!(m.memory.read_u64(dm + 8).unwrap(), nom);
        let datew = m.memory.read_u64(dm - 8).unwrap();
        assert_eq!(m.memory.read_u64(datew + 64).unwrap(), 8);
        assert_eq!(m.memory.read_u32(datew + 80).unwrap(), 7);
        let f = (0..8)
            .map(|i| m.memory.read_u64(thick + i * 8).unwrap())
            .collect::<Vec<_>>();
        let fnptr = 0x120012340;
        let context = 0x30001000;
        let old = 0x30002000;
        m.memory.write_u64(src, fnptr).unwrap();
        m.memory.write_u64(src + 8, context).unwrap();
        m.memory.write_u64(dst + 16, 0xfeedface).unwrap();
        m.call_guest(f[2], &[dst, src, 0], &[], 128).unwrap();
        assert_eq!(m.memory.read_u64(dst).unwrap(), fnptr);
        assert_eq!(m.memory.read_u64(dst + 8).unwrap(), context);
        m.memory.write_u64(dst + 8, old).unwrap();
        m.call_guest(f[3], &[dst, src, 0], &[], 128).unwrap();
        m.call_guest(f[1], &[dst, 0], &[], 128).unwrap();
        assert_eq!(
            *trace.lock().unwrap(),
            vec![
                (true, context),
                (true, context),
                (false, old),
                (false, context)
            ]
        );
        trace.lock().unwrap().clear();
        m.call_guest(f[4], &[dst, src, 0], &[], 128).unwrap();
        assert!(trace.lock().unwrap().is_empty());
        m.memory.write_u64(dst + 8, old).unwrap();
        m.call_guest(f[5], &[dst, src, 0], &[], 128).unwrap();
        assert_eq!(*trace.lock().unwrap(), vec![(false, old)]);
        m.memory.write_u64(dst + 8, 0).unwrap();
        assert_eq!(
            m.call_guest(f[6], &[dst, 1, 0], &[], 64).unwrap().exit_code,
            0
        );
        m.memory.write_u64(dst, 0).unwrap();
        m.memory.write_u64(dst + 8, context).unwrap();
        assert_eq!(
            m.call_guest(f[6], &[dst, 1, 0], &[], 64).unwrap().exit_code,
            1
        );
        m.call_guest(f[7], &[dst, 1, 1, 0], &[], 64).unwrap();
        assert_eq!(m.memory.read_u64(dst + 8).unwrap(), 0);
        assert_eq!(m.memory.read_u64(dst + 16).unwrap(), 0xfeedface);
        m.memory.write_u64(src, 0x123456789abcdef0).unwrap();
        m.memory.write_u64(dst + 8, 0xabcdef).unwrap();
        let copyi = m.memory.read_u64(i64w + 16).unwrap();
        m.call_guest(copyi, &[dst, src, 0], &[], 64).unwrap();
        assert_eq!(m.memory.read_u64(dst).unwrap(), 0x123456789abcdef0);
        assert_eq!(m.memory.read_u64(dst + 8).unwrap(), 0xabcdef);
        let voidcopy = m.memory.read_u64(voidw + 16).unwrap();
        m.call_guest(voidcopy, &[dst, src, voidfull + 8], &[], 64)
            .unwrap();
        assert_eq!(m.memory.read_u64(dst).unwrap(), 0x123456789abcdef0);
        let get = m.memory.read_u64(voidw + 48).unwrap();
        let settag = m.memory.read_u64(voidw + 56).unwrap();
        assert_eq!(
            m.call_guest(get, &[dst, 0, voidfull + 8], &[], 64)
                .unwrap()
                .exit_code,
            0
        );
        m.call_guest(settag, &[dst, 1, 1, voidfull + 8], &[], 64)
            .unwrap();
        assert_eq!(m.memory.read_u64(dst).unwrap(), 0x123456789abcde01);
        assert_eq!(
            m.call_guest(get, &[dst, 1, voidfull + 8], &[], 64)
                .unwrap()
                .exit_code,
            1
        );
        assert!(m.call_guest(get, &[dst, 2, voidfull + 8], &[], 64).is_err());
    }

    #[test]
    fn conformance_index_accepts_only_file_backed_relative_image_records() {
        let data = fixture();
        let mut macho = parse(&data).unwrap();
        let seg = macho
            .segments
            .iter()
            .find(|s| s.name == "__TEXT" && s.filesize >= 256)
            .unwrap()
            .clone();
        let first = seg.vmaddr + 64;
        let good = seg.vmaddr + 128;
        macho.sections.push(wineglass_macho::Section {
            name: "__swift5_proto".into(),
            segname: "__TEXT".into(),
            addr: first,
            size: 16,
            offset: 0,
            align: 2,
            flags: 0,
            reserved1: 0,
            reserved2: 0,
        });
        let mut mem = GuestMemory::new();
        mem.map_region(seg.vmaddr, seg.vmsize);
        mem.map_region(0x60000000, 4096);
        for (i, target) in [good, good, 0x60000000, 0].into_iter().enumerate() {
            let field = first + 4 * i as u64;
            if target != 0 {
                mem.write_u32(field, (target as i64 - field as i64) as i32 as u32)
                    .unwrap();
            }
        }
        let descriptors = swift_conformance_index::collect(&macho, data.len(), &mem);
        assert_eq!(descriptors, vec![good]);
        mem.set_swift_conformance_descriptors(descriptors);
        assert_eq!(mem.swift_conformance_descriptors(), &[good]);
    }

    #[test]
    fn swift_primitive_imports_bind_stable_separate_metadata_records() {
        let data = fixture();
        let mut macho = parse(&data).unwrap();
        let slot = macho
            .segments
            .iter()
            .find(|seg| seg.name != "__PAGEZERO" && seg.vmsize >= 32)
            .unwrap()
            .vmaddr;
        macho
            .libraries
            .push("/usr/lib/swift/libswiftCore.dylib".into());
        let ordinal = macho.libraries.len() as i64;
        for (off, name) in [(0, "_$sSiN"), (8, "_$sSiN"), (16, "_$sSbN")] {
            macho.imports.push(wineglass_macho::Import {
                name: name.into(),
                library_ordinal: ordinal,
                kind: ImportKind::Bind,
                slot_vmaddr: Some(slot + off),
                addend: 0,
            });
        }
        let stubs = StubRegistry::with_builtins();
        let plan = build_plan(&macho, &stubs).unwrap();
        let int_stub = plan
            .resolved_imports
            .iter()
            .find(|r| r.name == "_$sSiN")
            .unwrap();
        assert!(int_stub.known);
        let int_stub = int_stub.stub_addr;
        let m = load(&macho, &data, stubs).unwrap();
        let int = m.memory.read_u64(slot).unwrap();
        let boolean = m.memory.read_u64(slot + 16).unwrap();
        assert_eq!(m.memory.read_u64(slot + 8).unwrap(), int);
        assert_ne!(int, boolean);
        assert_ne!(int, int_stub);
        assert_eq!(m.stubs.resolved_symbol_name(int), Some("_$sSiN"));
        assert_eq!(m.stubs.resolved_symbol_name(boolean), Some("_$sSbN"));
        assert!(int < STUB_REGION_BASE && boolean < STUB_REGION_BASE);
        let ivwt = m.memory.read_u64(int - 8).unwrap();
        let bvwt = m.memory.read_u64(boolean - 8).unwrap();
        assert_ne!(ivwt, bvwt);
        assert_eq!(m.memory.read_u64(ivwt + 0x40).unwrap(), 8);
        assert_eq!(m.memory.read_u64(bvwt + 0x40).unwrap(), 1);
        assert_eq!(m.memory.read_u32(bvwt + 0x54).unwrap(), 254);
    }

    #[test]
    fn swift_empty_dictionary_uses_distinct_data_storage() {
        let data = fixture();
        let mut macho = parse(&data).unwrap();
        let slot = macho
            .segments
            .iter()
            .find(|seg| seg.name != "__PAGEZERO" && seg.vmsize >= 32)
            .unwrap()
            .vmaddr;
        for offset in [0, 8] {
            macho.imports.push(wineglass_macho::Import {
                name: "__swiftEmptyDictionarySingleton".into(),
                library_ordinal: 0,
                kind: ImportKind::Bind,
                slot_vmaddr: Some(slot + offset),
                addend: 0,
            });
        }
        let m = load(&macho, &data, StubRegistry::with_builtins()).unwrap();
        let object = m.memory.read_u64(slot).unwrap();
        assert_eq!(m.memory.read_u64(slot + 8).unwrap(), object);
        assert!(object < STUB_REGION_BASE);
        assert_eq!(m.memory.read_u64(object).unwrap(), 0); // unsupported ISA
        assert_eq!(m.memory.read_u64(object + 8).unwrap(), 0x80000004ffffffff);
        assert_eq!(m.memory.read_u64(object + 16).unwrap(), 0);
        assert_eq!(m.memory.read_u64(object + 24).unwrap(), 0);
        assert_eq!(m.memory.read_u64(object + 48).unwrap(), 1);
        assert_eq!(m.memory.read_u64(object + 56).unwrap(), 1);
        assert_eq!(m.memory.read_u64(object + 64).unwrap(), 0xfffffffffffffffe);
    }

    #[test]
    fn embedded_initializers_are_relative_to_their_own_text() {
        let data = fixture();
        let mut macho = parse(&data).unwrap();
        let mut m = load(&macho, &data, StubRegistry::with_builtins()).unwrap();
        let mut text = macho.segment_by_name("__TEXT").unwrap().clone();
        let base = 0x1_2000_0000;
        text.vmaddr = base;
        macho.segments.push(text);
        let mut init = macho.sections[0].clone();
        init.flags = 0x16;
        init.addr = base + 64;
        init.size = 4;
        macho.sections = vec![init];
        m.memory.map_region(base, 4096);
        m.memory.write_u32(base + 64, 128).unwrap();
        m.memory.write_u32(base + 128, 0xd65f03c0).unwrap();
        initialize(&macho, &mut m).unwrap();
        assert_eq!(m.steps, 1);
    }

    #[test]
    fn init_offsets_are_packed_32_bit_values_relative_to_text() {
        let data = fixture();
        let mut macho = parse(&data).unwrap();
        let base = macho
            .segments
            .iter()
            .find(|seg| seg.name == "__TEXT")
            .unwrap()
            .vmaddr;
        let mut m = load(&macho, &data, StubRegistry::with_builtins()).unwrap();
        let mut section = macho.sections[0].clone();
        section.flags = 0x16;
        section.addr = base + 64;
        section.size = 8;
        macho.sections = vec![section];
        for (off, value) in [
            (64, 128),
            (68, 136),
            (128, 0x52800028), // mov w8, #1
            (132, 0xd65f03c0), // ret
            (136, 0x52800048), // mov w8, #2
            (140, 0xd65f03c0),
        ] {
            m.memory.write_u32(base + off, value).unwrap();
        }
        let entry = m.cpu.pc;
        let steps = m.steps;
        initialize(&macho, &mut m).unwrap();
        assert_eq!(m.cpu.pc, entry);
        assert_eq!(m.steps - steps, 4);
    }

    #[test]
    fn darwin_tlv_copies_the_macho_template_separately_for_each_guest_thread() {
        use wineglass_macho::{Import, Section, Segment};

        const BASE: u64 = 0x1_0010_0000;
        const DESC_DATA: u64 = BASE + 0x100;
        const DESC_BSS: u64 = BASE + 0x118;
        const HANDLE: u64 = BASE + 0x180;
        const RESULT: u64 = BASE + 0x188;
        let mut bytes = fixture();
        let mut macho = parse(&bytes).unwrap();
        let fileoff = bytes.len();
        bytes.resize(fileoff + 0x1000, 0);
        let code = [
            0xa9bf_7bfdu32, // STP X29,X30,[SP,#-16]!
            0xf940_0008,    // LDR X8,[X0] (descriptor thunk)
            0xd63f_0100,    // BLR X8 (X0 is still the descriptor)
            0xaa00_03e9,    // MOV X9,X0
            0xb940_0120,    // LDR W0,[X9]
            0x1100_0400,    // ADD W0,W0,#1
            0xb900_0120,    // STR W0,[X9]
            0xa8c1_7bfd,    // LDP X29,X30,[SP],#16
            0xd65f_03c0,    // RET
        ];
        for (i, word) in code.into_iter().enumerate() {
            bytes[fileoff + i * 4..fileoff + i * 4 + 4].copy_from_slice(&word.to_le_bytes());
        }
        bytes[fileoff + 0x128..fileoff + 0x130].copy_from_slice(&0x10u64.to_le_bytes());
        bytes[fileoff + 0x140..fileoff + 0x144].copy_from_slice(&7u32.to_le_bytes());
        bytes[fileoff + 0x150..fileoff + 0x160].fill(0xff);
        macho.segments.push(Segment {
            name: "__TLS_TEST".into(),
            vmaddr: BASE,
            vmsize: 0x1000,
            fileoff: fileoff as u64,
            filesize: 0x1000,
            maxprot: 7,
            initprot: 7,
        });
        for (name, offset, size, kind) in [
            ("__thread_vars", 0x100, 48, 0x13),
            ("__thread_data", 0x140, 8, 0x11),
            ("__thread_bss", 0x150, 16, 0x12),
        ] {
            macho.sections.push(Section {
                name: name.into(),
                segname: "__TLS_TEST".into(),
                addr: BASE + offset,
                size,
                offset: if kind == 0x12 {
                    0
                } else {
                    (fileoff as u64 + offset) as u32
                },
                align: if kind == 0x12 { 4 } else { 3 },
                flags: kind,
                reserved1: 0,
                reserved2: 0,
            });
        }
        for (name, slot) in [
            ("__tlv_bootstrap", Some(DESC_DATA)),
            ("__tlv_bootstrap", Some(DESC_BSS)),
            ("_pthread_create", None),
            ("_pthread_join", None),
        ] {
            macho.imports.push(Import {
                name: name.into(),
                library_ordinal: 0,
                kind: if slot.is_some() {
                    ImportKind::Bind
                } else {
                    ImportKind::UndefinedSymbol
                },
                slot_vmaddr: slot,
                addend: 0,
            });
        }
        let stubs = StubRegistry::with_builtins();
        let plan = build_plan(&macho, &stubs).unwrap();
        let address = |name| {
            plan.resolved_imports
                .iter()
                .find(|r| r.name == name)
                .unwrap()
                .stub_addr
        };
        let mut m = load(&macho, &bytes, stubs).unwrap();
        assert_eq!(m.call_guest_callback(BASE, &[DESC_DATA], &[], 64), Ok(8));
        assert_eq!(m.call_guest_callback(BASE, &[DESC_DATA], &[], 64), Ok(9));
        assert_eq!(m.call_guest_callback(BASE, &[DESC_BSS], &[], 64), Ok(1));

        for (descriptor, expected) in [(DESC_DATA, 8), (DESC_BSS, 1)] {
            assert_eq!(
                m.call_guest_callback(
                    address("_pthread_create"),
                    &[HANDLE, 0, BASE, descriptor],
                    &[],
                    64
                ),
                Ok(0)
            );
            let handle = m.memory.read_u64(HANDLE).unwrap();
            assert_eq!(
                m.call_guest_callback(address("_pthread_join"), &[handle, RESULT], &[], 64),
                Ok(0)
            );
            assert_eq!(m.memory.read_u64(RESULT).unwrap(), expected);
        }
        assert_eq!(m.call_guest_callback(BASE, &[DESC_DATA], &[], 64), Ok(10));
        assert_eq!(m.call_guest_callback(BASE, &[DESC_BSS], &[], 64), Ok(2));
        assert_eq!(
            m.memory.read_u32(BASE + 0x140).unwrap(),
            7,
            "image template was not mutated"
        );
    }

    #[test]
    fn hello_runs_end_to_end_headless() {
        let data = fixture();
        let m = parse(&data).unwrap();
        let stubs = StubRegistry::with_builtins();
        let mut machine = load(&m, &data, stubs).unwrap();
        let out = machine.run(1_000_000).unwrap();
        assert_eq!(out.exit_code, 0);
        assert_eq!(
            out.stdout, "hello from iOS\n",
            "stub log: {:?}",
            out.stub_log
        );
    }
}
