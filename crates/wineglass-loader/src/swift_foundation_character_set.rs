//! Darwin Swift 5 SDK CharacterSet.swift stores one __CharacterSetStorage
//! native class reference, not a bitmap or an inline CF object. Its fixed
//! value layout is size/stride 8, alignment 8, non-POD, using native ARC.
//! No private storage class metadata, reflection or conformance is invented.
use super::{swift_foundation_date, Result};
use wineglass_runtime::GuestMemory;
pub(super) const ACCESSOR: &str = "_$s10Foundation12CharacterSetVMa";
pub(super) const NOMINAL: &str = "_$s10Foundation12CharacterSetVMn";
pub(super) const METADATA: &str = "_$s10Foundation12CharacterSetVN";
pub(super) const VWT: &str = "_$s10Foundation12CharacterSetVWV";
pub(super) const SYMBOLS: [&str; 4] = [ACCESSOR, NOMINAL, METADATA, VWT];
pub(super) fn supports(name: &str, lib: Option<&str>) -> bool {
    SYMBOLS.contains(&name)
        && matches!(
            lib,
            Some("/usr/lib/swift/libswiftFoundation.dylib" | "@rpath/libswiftFoundation.dylib")
        )
}
pub(super) fn bind(m: &mut GuestMemory, native_vwt: u64) -> Result<[u64; 4]> {
    if !m.is_native_swift_vwt(native_vwt) {
        return Err(super::LoaderError::Data(
            "CharacterSet needs certified native reference VWT",
        ));
    }
    swift_foundation_date::bind_nominal(m, native_vwt, b"CharacterSet\0", true)
}
