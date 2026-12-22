//! Primary exceptions for the bounded Darwin arm64 exact-type/catch-all unwinder.
//! See LLVM libc++abi src/cxa_exception.{h,cpp}. We own the allocation and
//! never convert a guest address into a host pointer.
use super::{GuestMemory, HeapState, StubRegistry};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

const HEADER: usize = 128;
const UNWIND: usize = 96;
const CLASS: u64 = 0x434c_4e47_432b_2b00; // libc++abi's native primary class

struct Active {
    object: u64,
    bytes: u64,
    caught: bool,
    // This subset has no guest personality callbacks, foreign cleanup, exception_ptr,
    // or rethrows. Do not silently drop ownership if a guest changes the header.
    header: [u8; HEADER],
}

pub(super) struct Primaries {
    heap: Arc<Mutex<HeapState>>,
    construction: HashMap<u64, u64>, // key is the *payload*, value includes its header
    threads: HashMap<u64, Active>,
}

impl Primaries {
    pub(super) fn new(heap: Arc<Mutex<HeapState>>) -> Self {
        Self {
            heap,
            construction: HashMap::new(),
            threads: HashMap::new(),
        }
    }

    pub(super) fn allocate(&mut self, mem: &mut GuestMemory, size: u64) -> Option<u64> {
        let bytes = size.max(1).checked_add(HEADER as u64)?;
        let mut heap = self.heap.lock().unwrap();
        let base = heap.alloc(bytes);
        if base == 0 {
            return None;
        }
        if !mem.is_mapped(base, bytes) {
            heap.free(base);
            return None;
        }
        const ZERO: [u8; 4096] = [0; 4096];
        for at in (0..bytes).step_by(ZERO.len()) {
            let count = (bytes - at).min(ZERO.len() as u64) as usize;
            if mem.write_bytes(base + at, &ZERO[..count]).is_err() {
                heap.free(base);
                return None;
            }
        }
        // Transfer ownership: arbitrary free(header) / realloc(header) in the guest
        // must not recycle a block still held by the C++ runtime. General alloc/free
        // paths stay unmodified and incur no per-allocation bookkeeping cost.
        let bytes = heap.live.remove(&base)?;
        let object = base + HEADER as u64;
        self.construction.insert(object, bytes);
        Some(object)
    }

    fn release(&self, object: u64, bytes: u64) {
        self.heap
            .lock()
            .unwrap()
            .push_free(object - HEADER as u64, HeapState::round16(bytes));
    }

    pub(super) fn free_unthrown(&mut self, object: u64) -> bool {
        let Some(bytes) = self.construction.remove(&object) else {
            return false;
        };
        self.release(object, bytes);
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn commit(
        &mut self,
        thread: u64,
        mem: &mut GuestMemory,
        object: u64,
        ty: u64,
        destructor: u64,
        selector: u32,
        action: u64,
        lsda: u64,
        landing: u64,
    ) -> Option<u64> {
        if self.threads.contains_key(&thread)
            || destructor != 0
            || ty == 0
            || selector == 0
            || selector > i32::MAX as u32
            || action == 0
            || lsda == 0
            || landing == 0
        {
            return None;
        }
        let bytes = *self.construction.get(&object)?;
        let base = object - HEADER as u64; // came from allocate
                                           // Darwin arm64 __cxa_exception: referenceCount, type, handlerCount/switch,
                                           // actionRecord, languageSpecificData, catchTemp, adjustedPtr, unwindHeader.
                                           // Cleanup is host-owned. No host function addresses are exposed to the guest.
        let mut header = [0u8; HEADER];
        for (off, value) in [
            (8, 1u64),
            (16, ty),
            (64, action),
            (72, lsda),
            (80, landing),
            (88, object),
            (UNWIND, CLASS),
        ] {
            header[off..off + 8].copy_from_slice(&value.to_le_bytes());
        }
        header[60..64].copy_from_slice(&selector.to_le_bytes());
        mem.write_bytes(base, &header).ok()?;
        self.construction.remove(&object);
        self.threads.insert(
            thread,
            Active {
                object,
                bytes,
                caught: false,
                header,
            },
        );
        Some(base + UNWIND as u64)
    }

    fn begin(&mut self, thread: u64, mem: &mut GuestMemory, unwind: u64) -> Option<u64> {
        let active = self.threads.get_mut(&thread)?;
        let base = active.object - HEADER as u64;
        if active.caught
            || unwind != base + UNWIND as u64
            || mem.read_array::<HEADER>(base).ok()? != active.header
        {
            return None;
        }
        mem.write_u32(base + 56, 1).ok()?; // handlerCount 0 -> 1
        active.header[56..60].copy_from_slice(&1u32.to_le_bytes());
        active.caught = true;
        Some(active.object)
    }

    fn end(&mut self, thread: u64, mem: &mut GuestMemory) -> Option<()> {
        let active = self.threads.get(&thread)?;
        let base = active.object - HEADER as u64;
        if !active.caught || mem.read_array::<HEADER>(base).ok()? != active.header {
            return None;
        }
        // Exactly one handler and one reference, no nontrivial destructor. Publish
        // the final state in a single checked write before releasing the block.
        let mut header = active.header;
        header[8..16].fill(0);
        header[56..60].fill(0);
        mem.write_bytes(base, &header).ok()?;
        let active = self.threads.remove(&thread)?;
        self.release(active.object, active.bytes);
        Some(())
    }
}

impl StubRegistry {
    /// Called only after the metadata walker found and preflighted a complete
    /// landing path. Failure leaves both guest memory and primary ownership intact.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn cxx_commit_primary(
        &mut self,
        thread: u64,
        mem: &mut GuestMemory,
        object: u64,
        ty: u64,
        destructor: u64,
        selector: u32,
        action: u64,
        lsda: u64,
        landing: u64,
    ) -> Option<u64> {
        self.cxx_primaries.as_ref()?.lock().unwrap().commit(
            thread, mem, object, ty, destructor, selector, action, lsda, landing,
        )
    }

    pub(crate) fn cxx_begin(
        &mut self,
        thread: u64,
        mem: &mut GuestMemory,
        unwind: u64,
    ) -> Option<u64> {
        self.cxx_primaries
            .as_ref()?
            .lock()
            .unwrap()
            .begin(thread, mem, unwind)
    }

    pub(crate) fn cxx_end(&mut self, thread: u64, mem: &mut GuestMemory) -> bool {
        self.cxx_primaries
            .as_ref()
            .is_some_and(|p| p.lock().unwrap().end(thread, mem).is_some())
    }
}

#[cfg(test)]
mod tests;
