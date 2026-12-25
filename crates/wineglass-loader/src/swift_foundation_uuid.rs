//! Foundation.UUID (Swift 5): one uuid_t field, sixteen UInt8 bytes.
//! Resilient external ABI, distinct canonical metadata and real POD witnesses.
use super::{swift_foundation_date, swift_pod, Result};
use wineglass_runtime::GuestMemory;
pub(super) const ACCESSOR: &str = "_$s10Foundation4UUIDVMa";
pub(super) const NOMINAL: &str = "_$s10Foundation4UUIDVMn";
pub(super) const METADATA: &str = "_$s10Foundation4UUIDVN";
pub(super) const VWT: &str = "_$s10Foundation4UUIDVWV";
pub(super) const SYMBOLS: [&str; 4] = [ACCESSOR, NOMINAL, METADATA, VWT];
pub(super) fn supports(name: &str, lib: Option<&str>) -> bool {
    SYMBOLS.contains(&name)
        && matches!(
            lib,
            Some("/usr/lib/swift/libswiftFoundation.dylib" | "@rpath/libswiftFoundation.dylib")
        )
}
pub(super) fn bind(m: &mut GuestMemory) -> Result<[u64; 4]> {
    let vwt = swift_pod::uuid_vwt(m)?;
    swift_foundation_date::bind_nominal(m, vwt, b"UUID\0", true)
}
