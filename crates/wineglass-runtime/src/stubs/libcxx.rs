//! arm64 libc++ alternate String layout. Bytes are not required to be UTF-8.
mod exception_storage;
mod istream;
mod nothrow;
mod numeric;
mod ostream;
mod sort_i32;
mod wide;

use super::*;
use std::sync::{Arc, Mutex};

fn read(mem: &GuestMemory, obj: u64) -> Option<Vec<u8>> {
    let b = mem.read_bytes(obj, 24).ok()?;
    if b[23] & 128 == 0 {
        return (b[23] <= 22).then(|| b[..b[23] as usize].to_vec());
    }
    let n = mem.read_u64(obj + 8).ok()?;
    if n > HEAP_SIZE {
        return None;
    }
    mem.read_bytes(mem.read_u64(obj).ok()?, n as usize).ok()
}

// A C++ char string is raw bytes, not a Unicode string. Never silently
// truncate it at a short diagnostic cap or replace invalid UTF-8.
fn read_terminated(mem: &GuestMemory, ptr: u64) -> Option<Vec<u8>> {
    let len = guest_strlen(mem, ptr)?;
    mem.read_bytes(ptr, usize::try_from(len).ok()?).ok()
}

fn find_byte(mem: &GuestMemory, obj: u64, needle: u8, pos: u64) -> Option<u64> {
    let repr = mem.read_array::<24>(obj).ok()?;
    if repr[23] & 128 == 0 {
        let len = u64::from(repr[23]);
        if len > 22 || pos >= len {
            return None;
        }
        return repr[pos as usize..len as usize]
            .iter()
            .position(|&b| b == needle)
            .map(|offset| pos + offset as u64);
    }
    let len = u64::from_le_bytes(repr[8..16].try_into().unwrap());
    if len > HEAP_SIZE {
        return None;
    }
    let base = u64::from_le_bytes(repr[..8].try_into().unwrap());
    mem.find_byte(base, len, pos, needle).ok().flatten()
}

fn short_repr(data: &[u8]) -> Option<[u8; 24]> {
    if data.len() > 22 {
        return None;
    }
    let mut inline = [0; 24];
    inline[..data.len()].copy_from_slice(data);
    inline[23] = data.len() as u8;
    Some(inline)
}

/// Snapshot only the requested bytes before writing a potentially aliased
/// destination. Construction never owns the previous destination contents.
fn construct_substring(
    mem: &mut GuestMemory,
    heap: &Mutex<HeapState>,
    dst: u64,
    src: u64,
    pos: u64,
    count: u64,
) -> Option<()> {
    let source = mem.read_array::<24>(src).ok()?;
    if source[23] & 128 == 0 {
        let len = u64::from(source[23]);
        if len > 22 || pos > len {
            return None;
        }
        let end = pos + count.min(len - pos);
        let repr = short_repr(&source[pos as usize..end as usize])?;
        return mem.write_bytes(dst, &repr).ok();
    }
    let base = u64::from_le_bytes(source[..8].try_into().unwrap());
    let len = u64::from_le_bytes(source[8..16].try_into().unwrap());
    // Keep the original full-range check even when the slice is empty.
    if len > HEAP_SIZE || pos > len || (len != 0 && !mem.is_mapped(base, len)) {
        return None;
    }
    let take = count.min(len - pos) as usize;
    let addr = base.checked_add(pos)?;
    if take <= 22 {
        let mut repr = [0; 24];
        if take != 0 {
            if mem.fast_string_paths {
                mem.read_into(addr, &mut repr[..take]).ok()?;
            } else if len - pos >= 22 {
                let bytes = mem.read_array::<22>(addr).ok()?;
                repr[..take].copy_from_slice(&bytes[..take]);
            } else {
                let tail = mem.read_bytes(addr, take).ok()?;
                repr[..take].copy_from_slice(&tail);
            }
        }
        repr[23] = take as u8;
        return mem.write_bytes(dst, &repr).ok();
    }
    let data = mem.read_bytes(addr, take).ok()?;
    // Preserve the old constructor's empty destination on allocation failure.
    mem.write_bytes(dst, &[0; 24]).ok()?;
    assign(mem, &mut heap.lock().unwrap(), dst, &data)
}

fn assign(mem: &mut GuestMemory, heap: &mut HeapState, obj: u64, data: &[u8]) -> Option<()> {
    let old = mem.read_bytes(obj, 24).ok()?;
    let mut b = [0; 24];
    if let Some(inline) = short_repr(data) {
        b = inline;
    } else {
        let n = data.len() as u64;
        let cap = (n + 16) & !15;
        let p = heap.alloc(cap);
        if p == 0 {
            return None;
        }
        mem.write_bytes(p, data).ok()?;
        mem.write_bytes(p + n, &[0]).ok()?;
        b[..8].copy_from_slice(&p.to_le_bytes());
        b[8..16].copy_from_slice(&n.to_le_bytes());
        b[16..].copy_from_slice(&(cap | (1 << 63)).to_le_bytes());
    }
    if old[23] & 128 != 0 {
        heap.free(mem.read_u64(obj).ok()?);
    }
    mem.write_bytes(obj, &b).ok()
}

// Darwin libc++ basic_stringbuf: base get/put pointers, a 24-byte
// string at +64, high-water mark at +88, openmode at +96. Keep the
// pointers consistent when the backing string crosses SSO or reallocates;
// linked libc++ str() uses [pbase, max(pptr, high_mark)), not string.size().
fn stringbuf_write(
    mem: &mut GuestMemory,
    heap: &Mutex<HeapState>,
    buffer: u64,
    bytes: &[u8],
) -> Option<()> {
    let dest = buffer.checked_add(64)?;
    if !mem.is_mapped(buffer, 100) {
        return None;
    }
    let mut data = read(mem, dest)?;
    let mode = mem.read_u32(buffer + 96).ok()?;
    let long = mem.read_bytes(dest + 23, 1).ok()?[0] & 128 != 0;
    let old_base = if long { mem.read_u64(dest).ok()? } else { dest };
    let old_end = old_base.checked_add(data.len() as u64)?;
    let pbase = mem.read_u64(buffer + 40).ok()?;
    let pptr = mem.read_u64(buffer + 48).ok()?;
    let cursor = if pbase == old_base && (old_base..=old_end).contains(&pptr) {
        (pptr - old_base) as usize
    } else if pbase == 0 && pptr == 0 {
        data.len()
    } else {
        return None;
    };
    let end = cursor.checked_add(bytes.len())?;
    if end > 4 * 1024 * 1024 {
        return None;
    }
    let gptr = mem.read_u64(buffer + 24).ok()?;
    let read_pos = if (old_base..=old_end).contains(&gptr) {
        (gptr - old_base) as usize
    } else {
        0
    };
    data.resize(data.len().max(end), 0);
    data[cursor..end].copy_from_slice(bytes);
    assign(mem, &mut heap.lock().unwrap(), dest, &data)?;
    let base = if data.len() > 22 {
        mem.read_u64(dest).ok()?
    } else {
        dest
    };
    let high = base.checked_add(data.len() as u64)?;
    // Expose only initialized bytes as the put area. Future xsputn calls
    // grow the backing string safely instead of writing uninitialized capacity.
    mem.write_u64(buffer + 40, base).ok()?;
    mem.write_u64(buffer + 48, base.checked_add(end as u64)?)
        .ok()?;
    mem.write_u64(buffer + 56, high).ok()?;
    mem.write_u64(buffer + 88, high).ok()?;
    if mode & 8 != 0 {
        mem.write_u64(buffer + 16, base).ok()?;
        mem.write_u64(buffer + 24, base.checked_add(read_pos as u64)?)
            .ok()?;
        mem.write_u64(buffer + 32, high).ok()?;
    }
    Some(())
}

// Resize changes the logical byte count, not the encoding. In particular,
// a stream can resize to NUL-fill, then write binary bytes into the result.
fn resize(
    mem: &mut GuestMemory,
    heap: &Mutex<HeapState>,
    object: u64,
    new_len: u64,
    byte: u8,
) -> Result<(), &'static str> {
    const LONG: u64 = 1 << 63;
    const CHUNK: u64 = 4096;
    if new_len >= HEAP_SIZE {
        return Err("length_error (guest C++ exceptions are not emulated)");
    }

    let mut repr: [u8; 24] = mem
        .read_bytes(object, 24)
        .map_err(|_| "invalid string object")?
        .try_into()
        .expect("string header width");
    let is_long = repr[23] & 128 != 0;
    let (ptr, len, cap) = if is_long {
        let ptr = u64::from_le_bytes(repr[0..8].try_into().unwrap());
        let len = u64::from_le_bytes(repr[8..16].try_into().unwrap());
        let cap = u64::from_le_bytes(repr[16..24].try_into().unwrap()) & !LONG;
        if ptr == 0
            || cap > HEAP_SIZE
            || len >= cap
            || !mem.is_mapped(ptr, cap)
            || (ptr < object + 24 && object < ptr + cap)
        {
            return Err("invalid long string storage");
        }
        (ptr, len, cap)
    } else {
        let len = u64::from(repr[23]);
        if len > 22 {
            return Err("invalid short string length");
        }
        (object, len, 23)
    };
    if new_len == len {
        return Ok(());
    }
    if !is_long && new_len < cap {
        if new_len > len {
            repr[len as usize..new_len as usize].fill(byte);
        }
        repr[new_len as usize] = 0;
        repr[23] = new_len as u8;
        return mem
            .write_bytes(object, &repr)
            .map_err(|_| "invalid string object");
    }

    let write_tail = |mem: &mut GuestMemory, base| {
        let bytes = [byte; CHUNK as usize];
        let mut offset = len;
        while offset < new_len {
            let count = (new_len - offset).min(CHUNK);
            mem.write_bytes(base + offset, &bytes[..count as usize])?;
            offset += count;
        }
        mem.write_bytes(base + new_len, &[0])
    };
    if new_len < cap {
        write_tail(mem, ptr).map_err(|_| "invalid long string storage")?;
        return mem
            .write_u64(object + 8, new_len)
            .map_err(|_| "invalid string object");
    }

    // The guest heap length includes the trailing NUL. Keep the old buffer
    // intact until the new contents, terminator, and header are installed.
    let new_cap = (new_len + 16) & !15;
    let mut heap = heap.lock().unwrap();
    let new_ptr = heap.alloc(new_cap);
    if new_ptr == 0 {
        return Err("bad_alloc (guest C++ exceptions are not emulated)");
    }
    let publish = (|| {
        let mut offset = 0;
        while offset < len {
            let count = (len - offset).min(CHUNK);
            let copy = mem.read_bytes(ptr + offset, count as usize)?;
            mem.write_bytes(new_ptr + offset, &copy)?;
            offset += count;
        }
        write_tail(mem, new_ptr)?;
        repr[0..8].copy_from_slice(&new_ptr.to_le_bytes());
        repr[8..16].copy_from_slice(&new_len.to_le_bytes());
        repr[16..24].copy_from_slice(&(new_cap | LONG).to_le_bytes());
        mem.write_bytes(object, &repr)
    })();
    if publish.is_err() {
        heap.free(new_ptr);
        return Err("invalid resized string storage");
    }
    if is_long {
        heap.free(ptr);
    }
    Ok(())
}

// Itanium ABI public, unambiguous base traversal. The object vptr points
// past offset-to-top and the dynamic type_info pointer.
fn dynamic_cast(a: &StubArgs, mem: &GuestMemory) -> Option<u64> {
    let [obj, source, target, ..] = a.args;
    let vptr = mem.read_u64(obj).ok()?;
    let top = obj.wrapping_add(mem.read_u64(vptr.checked_sub(16)?).ok()?);
    let ty = mem.read_u64(vptr - 8).ok()?;
    let mut pending = vec![(ty, top)];
    let mut seen = std::collections::HashSet::new();
    let mut found = None;
    while let Some((info, ptr)) = pending.pop() {
        if !seen.insert((info, ptr)) {
            continue;
        }
        if seen.len() > 256 || info > u64::MAX - 4096 {
            return None;
        }
        if info == target {
            if found.is_some() {
                return None;
            }
            found = Some(ptr);
        }
        let table = mem.read_u64(info).ok()?;
        let Some(symbol) = a.addr_names.get(&table.wrapping_sub(16)) else {
            continue;
        };
        if symbol.contains("__si_class_type_info") {
            pending.push((mem.read_u64(info + 16).ok()?, ptr));
        } else if symbol.contains("__vmi_class_type_info") {
            let n = mem.read_u32(info + 20).ok()?;
            if n > 128 {
                return None;
            }
            for i in 0..n as u64 {
                let base = info + 24 + i * 16;
                let flags = mem.read_u64(base + 8).ok()?;
                if flags & 2 == 0 {
                    continue;
                }
                let mut offset = ((flags as i64) >> 8) as u64;
                if flags & 1 != 0 {
                    offset = mem
                        .read_u64(mem.read_u64(ptr).ok()?.wrapping_add(offset))
                        .ok()?;
                }
                pending.push((mem.read_u64(base).ok()?, ptr.wrapping_add(offset)));
            }
        }
    }
    if seen.contains(&(source, obj)) {
        found
    } else {
        None
    }
}

// libc++ returns an lvalue reference. Do not copy the byte to host storage.
fn char_at(mem: &GuestMemory, object: u64, index: u64) -> Result<u64, &'static str> {
    let header = mem
        .read_bytes(object, 24)
        .map_err(|_| "invalid string object")?;
    let (base, count) = if header[23] & 128 == 0 {
        if header[23] > 22 {
            return Err("invalid short string length");
        }
        (object, u64::from(header[23]))
    } else {
        let base = u64::from_le_bytes(header[..8].try_into().expect("string header width"));
        let len = u64::from_le_bytes(header[8..16].try_into().expect("string header width"));
        if base == 0 || len > HEAP_SIZE {
            return Err("invalid long string storage");
        }
        (base, len)
    };
    if index >= count {
        return Err("out_of_range (guest C++ exceptions are not emulated)");
    }
    let addr = base.checked_add(index).ok_or("string address overflow")?;
    if !mem.is_mapped(addr, 1) {
        return Err("unmapped string byte");
    }
    Ok(addr)
}

// Legacy libc++ __grow_by leaves the new length, gap and terminator to its caller.
fn grow_by(mem: &mut GuestMemory, heap: &mut HeapState, args: [u64; 8]) -> Option<()> {
    let [obj, cap, delta, len, prefix, erase, gap, _] = args;
    let header = mem.read_array::<24>(obj).ok()?;
    let long = header[23] & 128 != 0;
    let old = if long {
        let stored = mem.read_u64(obj + 16).ok()? & !(1 << 63);
        if stored != cap.checked_add(1)? || mem.read_u64(obj + 8).ok()? != len {
            return None;
        }
        mem.read_u64(obj).ok()?
    } else {
        if cap != 22 || u64::from(header[23]) != len {
            return None;
        }
        obj
    };
    let tail = prefix.checked_add(erase)?;
    let remaining = len.checked_sub(tail)?;
    let after = prefix.checked_add(gap)?;
    let want = cap.checked_add(delta)?.max(cap.checked_mul(2)?);
    let bytes = want.checked_add(16)? & !15;
    if len > cap
        || bytes > HEAP_SIZE
        || after.checked_add(remaining)? >= bytes
        || !mem.is_mapped(old, len)
    {
        return None;
    }
    let ptr = heap.alloc(bytes);
    if ptr == 0 {
        return None;
    }
    let result = (|| {
        for (start, dest, length) in [(0, 0, prefix), (tail, after, remaining)] {
            for at in (0..length).step_by(4096) {
                let data = mem
                    .read_bytes(old + start + at, (length - at).min(4096) as usize)
                    .ok()?;
                mem.write_bytes(ptr + dest + at, &data).ok()?;
            }
        }
        let mut next = header;
        next[..8].copy_from_slice(&ptr.to_le_bytes());
        next[16..].copy_from_slice(&(bytes | (1 << 63)).to_le_bytes());
        mem.write_bytes(obj, &next).ok()
    })();
    if result.is_none() {
        heap.free(ptr);
    } else if long {
        heap.free(old);
    }
    result
}

pub(super) fn install(reg: &mut StubRegistry, heap: Arc<Mutex<HeapState>>) {
    istream::install(reg);
    // basic_string::copy copies raw bytes and does not append NUL.
    reg.register(
        "_ZNKSt3__112basic_stringIcNS_11char_traitsIcEENS_9allocatorIcEEE4copyEPcmm",
        stub_handler(|a, mem, _| {
            let [obj, dest, count, pos, ..] = a.args;
            let Some(data) = read(mem, obj) else {
                return StubOutcome::Exit(134);
            };
            if pos > data.len() as u64 {
                return StubOutcome::Exit(134);
            }
            let take = count.min(data.len() as u64 - pos) as usize;
            if take != 0
                && mem
                    .write_bytes(dest, &data[pos as usize..pos as usize + take])
                    .is_err()
            {
                return StubOutcome::Exit(134);
            }
            StubOutcome::Return(take as u64)
        }),
    );

    // Darwin libc++ steady_clock::time_point holds an int64 nanosecond duration.
    reg.register(
        "_ZNSt3__16chrono12steady_clock3nowEv",
        stub_handler(|_, _, _| StubOutcome::Return(wineglass_host::monotonic_nanos())),
    );

    // The guest scheduler cannot switch threads inside a native handler.
    // libc++ stores both counts biased by one, so -1 means expired.
    reg.register(
        "_ZNSt3__119__shared_weak_count4lockEv",
        stub_handler(|a, mem, _| {
            let control = a.args[0];
            let Some(slot) = control.checked_add(8) else {
                return StubOutcome::Return(0);
            };
            let Ok(count) = mem.read_u64(slot) else {
                return StubOutcome::Return(0);
            };
            if count >= i64::MAX as u64 || mem.write_u64(slot, count + 1).is_err() {
                return StubOutcome::Return(0);
            }
            StubOutcome::Return(control)
        }),
    );
    reg.register(
        "_ZNSt3__119__shared_weak_count14__release_weakEv",
        stub_handler(|a, mem, _| {
            let control = a.args[0];
            let Some(slot) = control.checked_add(16) else {
                return StubOutcome::Exit(134);
            };
            let Ok(count) = mem.read_u64(slot) else {
                return StubOutcome::Exit(134);
            };
            if count > 0 {
                if count > i64::MAX as u64 || mem.write_u64(slot, count - 1).is_err() {
                    return StubOutcome::Exit(134);
                }
                return StubOutcome::Return(0);
            }
            // Dispatch __on_zero_shared_weak through the guest vtable.
            let Some(target) = mem
                .read_u64(control)
                .ok()
                .and_then(|v| v.checked_add(24))
                .and_then(|slot| mem.read_u64(slot).ok())
                .filter(|&v| v != 0)
            else {
                return StubOutcome::Exit(134);
            };
            StubOutcome::GuestCallback(GuestCallback::new(
                target,
                [control, 0, 0, 0, 0, 0, 0, 0],
                |_, _| GuestCallbackResult::Return(0),
            ))
        }),
    );

    ostream::install(reg);
    // Darwin libc++ random_device draws from the host operating-system RNG.
    for variant in ["C1", "C2"] {
        reg.register(
            &format!("_ZNSt3__113random_device{variant}ERKNS_12basic_stringIcNS_11char_traitsIcEENS_9allocatorIcEEEE"),
            stub_handler(|a, _, _| StubOutcome::Return(a.args[0])),
        );
    }
    for variant in ["D1", "D2"] {
        reg.register(
            &format!("_ZNSt3__113random_device{variant}Ev"),
            stub_handler(|_, _, _| StubOutcome::Return(0)),
        );
    }
    reg.register(
        "_ZNSt3__113random_deviceclEv",
        stub_handler(|_, _, _| {
            let mut bytes = [0u8; 4];
            match getrandom::fill(&mut bytes) {
                Ok(()) => StubOutcome::Return(u32::from_ne_bytes(bytes) as u64),
                Err(_) => StubOutcome::Exit(134),
            }
        }),
    );

    // Narrow libc++ output streams. Store the buffer in the guest stringbuf's
    // own basic_string so its destructor follows the normal allocator path.
    reg.register(
        "_ZNSt3__18ios_base4initEPv",
        stub_handler(|a, mem, _| {
            let ios = a.args[0];
            let _ = mem.write_bytes(ios.wrapping_add(8), &[0; 136]);
            let _ = mem.write_u32(ios.wrapping_add(8), 0x1002);
            let _ = mem.write_u64(ios.wrapping_add(40), a.args[1]);
            StubOutcome::Return(ios)
        }),
    );
    for width in ["c", "w"] {
        reg.register(
            &format!("_ZNSt3__113basic_ostreamI{width}NS_11char_traitsI{width}EEE6sentryC1ERS3_"),
            stub_handler(|a, mem, _| {
                let stream = a.args[1];
                // A failed sentry must initialize its bool too: guest stack bytes
                // are not guaranteed zero, and a false positive dereferences a
                // null or unmapped stream vtable in the caller.
                let mut good = false;
                if let Some(ios) = ostream::ios_address(mem, stream) {
                    good = mem.read_u32(ios + 32).ok() == Some(0);
                    if good && mem.read_u32(ios + 144).ok() == Some(u32::MAX) {
                        let _ = mem.write_u32(ios + 144, 32);
                    }
                }
                let _ = mem.write_bytes(a.args[0], &[good as u8]);
                StubOutcome::Return(a.args[0])
            }),
        );
    }
    // The base owns a vptr, locale, and six get/put pointers. Guest-derived
    // stringbuf constructors install their own vptr but expect null buffer
    // endpoints from this base constructor, even on reused stack storage.
    reg.register(
        "_ZNSt3__115basic_streambufIcNS_11char_traitsIcEEEC2Ev",
        stub_handler(|a, mem, _| {
            if mem.write_bytes(a.args[0], &[0; 64]).is_err() {
                StubOutcome::Exit(134)
            } else {
                StubOutcome::Return(a.args[0])
            }
        }),
    );
    let storage = heap.clone();
    reg.register(
        "_ZNSt3__115basic_streambufIcNS_11char_traitsIcEEE6xsputnEPKcl",
        stub_handler(move |a, mem, _| {
            let count = a.args[2];
            if count <= 4 * 1024 * 1024 {
                if let Ok(extra) = mem.read_bytes(a.args[1], count as usize) {
                    if stringbuf_write(mem, &storage, a.args[0], &extra).is_some() {
                        return StubOutcome::Return(count);
                    }
                }
            }
            StubOutcome::Return(0)
        }),
    );
    let storage = heap.clone();
    reg.register(
        "_ZNKSt3__115basic_stringbufIcNS_11char_traitsIcEENS_9allocatorIcEEE3strEv",
        stub_handler(move |a, mem, _| {
            let dst = a.all_regs[8];
            if let Some(data) = read(mem, a.args[0].wrapping_add(64)) {
                if mem.write_bytes(dst, &[0; 24]).is_err()
                    || assign(mem, &mut storage.lock().unwrap(), dst, &data).is_none() {
                    eprintln!("[compatibility] stringbuf::str failed to construct its result at call_site={:#x}", a.call_site);
                    return StubOutcome::Exit(134);
                }

            }
            StubOutcome::Return(dst)
        }),
    );
    for sym in [
        "_ZNSt3__113basic_ostreamIwNS_11char_traitsIwEEE6sentryD1Ev",
        "_ZNSt3__113basic_ostreamIcNS_11char_traitsIcEEE6sentryD1Ev",
        "_ZNSt3__113basic_ostreamIcNS_11char_traitsIcEEED2Ev",
        "_ZNSt3__115basic_streambufIcNS_11char_traitsIcEEED2Ev",
        "_ZNSt3__19basic_iosIcNS_11char_traitsIcEEED2Ev",
    ] {
        reg.register(sym, stub_handler(|a, _, _| StubOutcome::Return(a.args[0])));
    }
    wide::install(reg, &heap);
    exception_storage::install(reg, &heap);
    let growth = heap.clone();
    reg.register(
        "_ZNSt3__112basic_stringIcNS_11char_traitsIcEENS_9allocatorIcEEE9__grow_byEmmmmmm",
        stub_handler(
            move |a, mem, _| match grow_by(mem, &mut growth.lock().unwrap(), a.args) {
                Some(()) => StubOutcome::Return(0),
                None => StubOutcome::Exit(134),
            },
        ),
    );
    nothrow::install(reg, &heap);
    sort_i32::install(reg);
    numeric::install(reg);

    for kind in ['i', 'j', 'l', 'm', 'x', 'y'] {
        reg.register(&format!("_ZNSt3__19to_stringE{kind}"),stub_handler(move |a,mem,_|{
            // AArch64 Darwin returns a nontrivial std::string through x8.
            // Every integral overload fits the alternate inline string layout.
            let dst=a.all_regs[8];
            let decimal=match kind {'i'=>(a.args[0] as i32).to_string(),'j'=>(a.args[0] as u32).to_string(),'l'|'x'=>(a.args[0] as i64).to_string(),_=>a.args[0].to_string()};
            let inline=short_repr(decimal.as_bytes()).expect("integer decimal fits inline");
            if dst==0||mem.write_bytes(dst,&inline).is_err(){eprintln!("[compatibility] std::to_string: invalid result storage at call_site=0x{:x}",a.call_site);return StubOutcome::Exit(134)}
            StubOutcome::Return(dst)
        }));
    }

    for op in ["6__initEPKcm", "C1ERKS5_", "C2ERKS5_", "7reserveEm"] {
        let h = heap.clone();
        let symbol = format!("_ZNSt3__112basic_stringIcNS_11char_traitsIcEENS_9allocatorIcEEE{op}");
        reg.register(
            &symbol,
            stub_handler(move |a, mem, _| {
                let [dst, src, n, ..] = a.args;
                if op == "7reserveEm" {
                    let Ok(header) = mem.read_array::<24>(dst) else {
                        return StubOutcome::Exit(134);
                    };
                    let (len, cap) = if header[23] & 128 != 0 {
                        (
                            u64::from_le_bytes(header[8..16].try_into().unwrap()),
                            u64::from_le_bytes(header[16..24].try_into().unwrap()) & !(1 << 63),
                        )
                    } else {
                        (u64::from(header[23]), 23)
                    };
                    if src >= cap
                        && (resize(mem, &h, dst, src, 0).is_err()
                            || resize(mem, &h, dst, len, 0).is_err())
                    {
                        return StubOutcome::Exit(134);
                    }
                    return StubOutcome::Return(0);
                }
                let bytes = if op == "6__initEPKcm" {
                    if n > HEAP_SIZE {
                        return StubOutcome::Exit(134);
                    }
                    mem.read_bytes(src, n as usize).ok()
                } else {
                    read(mem, src)
                };
                let Some(data) = bytes else {
                    return StubOutcome::Exit(134);
                };
                // Constructors receive uninitialized storage, never free its old bits.
                if mem.write_bytes(dst, &[0; 24]).is_err()
                    || assign(mem, &mut h.lock().unwrap(), dst, &data).is_none()
                {
                    return StubOutcome::Exit(134);
                }
                StubOutcome::Return(dst)
            }),
        );
    }

    let append_heap = heap.clone();
    reg.register(
        "_ZNSt3__112basic_stringIcNS_11char_traitsIcEENS_9allocatorIcEEE6appendEmc",
        stub_handler(move |a, mem, _| {
            let [object, count, byte, ..] = a.args;
            let length = match mem.read_bytes(object, 24) {
                Ok(header) if header[23] & 128 != 0 => {
                    u64::from_le_bytes(header[8..16].try_into().unwrap())
                }
                Ok(header) => u64::from(header[23]),
                Err(_) => return StubOutcome::Exit(134),
            };
            match resize(
                mem,
                &append_heap,
                object,
                length.saturating_add(count),
                byte as u8,
            ) {
                Ok(()) => StubOutcome::Return(object),
                Err(message) => {
                    eprintln!(
                        "[compatibility] basic_string::append: {message} at call_site=0x{:x}",
                        a.call_site
                    );
                    StubOutcome::Exit(134)
                }
            }
        }),
    );

    let resize_heap = heap.clone();
    reg.register(
        "_ZNSt3__112basic_stringIcNS_11char_traitsIcEENS_9allocatorIcEEE6resizeEmc",
        stub_handler(move |a, mem, _| {
            let [object, len, byte, ..] = a.args;
            match resize(mem, &resize_heap, object, len, byte as u8) {
                Ok(()) => StubOutcome::Return(0),
                Err(message) => {
                    eprintln!(
                        "[compatibility] basic_string::resize: {message} at call_site=0x{:x}",
                        a.call_site
                    );
                    StubOutcome::Exit(134)
                }
            }
        }),
    );

    for prefix in ["_ZNSt3", "_ZNKSt3"] {
        let symbol =
            format!("{prefix}__112basic_stringIcNS_11char_traitsIcEENS_9allocatorIcEEE2atEm");
        reg.register(
            &symbol,
            stub_handler(|a, mem, _| match char_at(mem, a.args[0], a.args[1]) {
                Ok(address) => StubOutcome::Return(address),
                Err(message) => {
                    eprintln!(
                        "[compatibility] basic_string::at: {message} at call_site=0x{:x}",
                        a.call_site
                    );
                    StubOutcome::Exit(134)
                }
            }),
        );
    }

    reg.register(
        "__dynamic_cast",
        stub_handler(|a, mem, _| StubOutcome::Return(dynamic_cast(a, mem).unwrap_or(0))),
    );
    let add_heap = heap.clone();
    reg.register("_ZNSt3__1plIcNS_11char_traitsIcEENS_9allocatorIcEEEENS_12basic_stringIT_T0_T1_EEPKS6_RKS9_",stub_handler(move |a,mem,_|{
        // Indirect class return in x8. The result is uninitialized storage.
        let dst=a.all_regs[8];
        let Some(mut bytes)=read_terminated(mem,a.args[0]) else {return StubOutcome::Return(0)};
        let Some(suffix)=read(mem,a.args[1]) else {return StubOutcome::Return(0)};
        bytes.extend(suffix);
        if mem.write_bytes(dst,&[0;24]).is_err(){return StubOutcome::Return(0)}
        let _=assign(mem,&mut add_heap.lock().unwrap(),dst,&bytes);
        StubOutcome::Return(dst)
    }));
    // libc++ hash table bucket growth. A table cannot exceed the guest heap.
    reg.register(
        "_ZNSt3__112__next_primeEm",
        stub_handler(|a, _, _| {
            let mut n = a.args[0];
            if n == 0 || n > HEAP_SIZE {
                return StubOutcome::Return(0);
            }
            if n <= 2 {
                return StubOutcome::Return(2);
            }
            n |= 1;
            loop {
                let mut d = 3;
                while d * d <= n && n % d != 0 {
                    d += 2;
                }
                if d * d > n {
                    return StubOutcome::Return(n);
                }
                n += 2;
            }
        }),
    );
    // Single guest execution thread. The first byte is the ABI completion flag.
    reg.register(
        "__cxa_guard_acquire",
        stub_handler(|a, mem, _| {
            StubOutcome::Return(mem.read_bytes(a.args[0], 1).is_ok_and(|b| b[0] == 0) as u64)
        }),
    );
    for (symbol, flag) in [("__cxa_guard_release", 1), ("__cxa_guard_abort", 0)] {
        reg.register(
            symbol,
            stub_handler(move |a, mem, _| {
                let _ = mem.write_bytes(a.args[0], &[flag]);
                StubOutcome::Return(0)
            }),
        );
    }
    reg.register(
        "_ZNKSt3__112basic_stringIcNS_11char_traitsIcEENS_9allocatorIcEEE4findEcm",
        stub_handler(|a, mem, _| {
            let [obj, needle, pos, ..] = a.args;
            StubOutcome::Return(find_byte(mem, obj, needle as u8, pos).unwrap_or(u64::MAX))
        }),
    );
    // Explicit-length comparison can contain NULs or non-UTF8 bytes. The
    // distinction matters when native runtimes compare generated symbol names.
    reg.register(
        "_ZNKSt3__112basic_stringIcNS_11char_traitsIcEENS_9allocatorIcEEE7compareEmmPKcm",
        stub_handler(|a, mem, _| {
            let [obj, pos, count, ptr, other_count, ..] = a.args;
            let Some(data) = read(mem, obj) else {
                return StubOutcome::Exit(134);
            };
            if pos > data.len() as u64 || other_count > HEAP_SIZE {
                return StubOutcome::Exit(134);
            }
            let start = pos as usize;
            let n = count.min((data.len() - start) as u64) as usize;
            let other = if other_count == 0 {
                Vec::new()
            } else {
                let Ok(bytes) = mem.read_bytes(ptr, other_count as usize) else {
                    return StubOutcome::Exit(139);
                };
                bytes
            };
            let sign = match data[start..start + n].cmp(&other) {
                std::cmp::Ordering::Less => -1i32,
                std::cmp::Ordering::Equal => 0,
                std::cmp::Ordering::Greater => 1,
            };
            StubOutcome::Return(sign as u32 as u64)
        }),
    );
    for op in ["5rfindEcm", "7compareEPKc", "7compareEmmPKc"] {
        let name = format!("_ZNKSt3__112basic_stringIcNS_11char_traitsIcEENS_9allocatorIcEEE{op}");
        reg.register(
            &name,
            stub_handler(move |a, mem, _| {
                let [obj, x, y, z, ..] = a.args;
                let data = read(mem, obj).unwrap_or_default();
                if op.contains("compare") {
                    let (slice, ptr) = if op == "7compareEPKc" {
                        (&data[..], x)
                    } else {
                        (data.get(x as usize..).unwrap_or_default(), z)
                    };
                    let slice = if op == "7compareEPKc" {
                        slice
                    } else {
                        &slice[..slice.len().min(y as usize)]
                    };
                    let Some(other) = read_terminated(mem, ptr) else {
                        return StubOutcome::Exit(134);
                    };
                    return StubOutcome::Return(slice.cmp(&other) as i32 as u32 as u64);
                }
                let pos = data[..data.len().min(y.saturating_add(1) as usize)]
                    .iter()
                    .rposition(|b| *b == x as u8);
                StubOutcome::Return(pos.map_or(u64::MAX, |i| i as u64))
            }),
        );
    }
    for kind in ["C1", "C2"] {
        let h = heap.clone();
        reg.register(
            &format!("_ZNSt3__112basic_stringIcNS_11char_traitsIcEENS_9allocatorIcEEE{kind}ERKS5_mmRKS4_"),
            stub_handler(move |a, mem, _| {
                let [dst, src, pos, count, ..] = a.args;
                if construct_substring(mem, &h, dst, src, pos, count).is_some() {
                    return StubOutcome::Return(dst);
                }
                eprintln!(
                    "[libc++] invalid string or allocation failure at {:#x}",
                    a.call_site
                );
                StubOutcome::Return(0)
            }),
        );
    }
    for op in [
        "aSERKS5_",
        "aSEc",
        "D1Ev",
        "6assignEPKc",
        "6assignEPKcm",
        "6appendEPKc",
        "6appendEPKcm",
        "9push_backEc",
        "7replaceEmmPKcm",
        "7replaceEmmPKc",
        "6insertEmPKcm",
        "6insertEmPKc",
        "5eraseEmm",
    ] {
        let h = heap.clone();
        let symbol = format!("_ZNSt3__112basic_stringIcNS_11char_traitsIcEENS_9allocatorIcEEE{op}");
        reg.register(
            &symbol,
            stub_handler(move |a, mem, _| {
                let [dst, src, n, ..] = a.args;
                let data = match op {
                    "7replaceEmmPKcm" | "7replaceEmmPKc" | "6insertEmPKcm" | "6insertEmPKc"
                    | "5eraseEmm" => read(mem, dst).and_then(|mut data| {
                        let pos = src as usize;
                        if pos > data.len() {
                            return None;
                        }
                        let insert = op.starts_with("6insert");
                        let end = if insert {
                            pos
                        } else {
                            pos.saturating_add(n as usize).min(data.len())
                        };
                        let i = if insert { 2 } else { 3 };
                        let addition = if op == "5eraseEmm" {
                            vec![]
                        } else if op.ends_with('m') {
                            let len = a.args[i + 1];
                            if len > HEAP_SIZE {
                                return None;
                            }
                            mem.read_bytes(a.args[i], len as usize).ok()?
                        } else {
                            read_terminated(mem, a.args[i])?
                        };
                        data.splice(pos..end, addition);
                        Some(data)
                    }),
                    "D1Ev" => Some(Vec::new()),
                    "aSERKS5_" => read(mem, src),
                    "9push_backEc" | "aSEc" => Some(vec![src as u8]),
                    _ if op.ends_with('m') && n <= HEAP_SIZE => {
                        mem.read_bytes(src, n as usize).ok()
                    }
                    _ if op.ends_with('c') => read_terminated(mem, src),
                    _ => None,
                };
                let result = data.and_then(|mut data| {
                    if op.starts_with("6append") || op == "9push_backEc" {
                        let mut prefix = read(mem, dst)?;
                        prefix.append(&mut data);
                        data = prefix;
                    }
                    assign(mem, &mut h.lock().unwrap(), dst, &data)
                });
                if result.is_none() {
                    eprintln!(
                        "[libc++] invalid string or allocation failure at {:#x}",
                        a.call_site
                    );
                    return StubOutcome::Return(0);
                }
                StubOutcome::Return(dst)
            }),
        );
    }
}

#[test]
fn short_and_long() {
    let mut mem = GuestMemory::new();
    mem.map_region(HEAP_BASE, HEAP_SIZE);
    let mut h = HeapState::new();
    for n in [22, 23, 60, 0] {
        let data = vec![42; n];
        assign(&mut mem, &mut h, HEAP_BASE, &data).unwrap();
        assert_eq!(read(&mem, HEAP_BASE).unwrap(), data);
    }
}

#[cfg(test)]
mod to_string_tests {
    use super::*;
    use crate::{CpuState, Machine};

    const SYMBOL: &str = "__ZNSt3__19to_stringEy";
    const OBJECT: u64 = 0x1108;
    const STUB: u64 = 0x3000;
    const ENTRY: u64 = 0x1000;

    fn call(
        reg: &mut StubRegistry,
        mem: &mut GuestMemory,
        value: u64,
        out: u64,
    ) -> Option<StubOutcome> {
        let mut regs = [0; 31];
        regs[0] = value;
        regs[8] = out;
        reg.dispatch_fp(
            SYMBOL,
            [value, 0, 0, 0, 0, 0, 0, 0],
            [0; 8],
            0,
            STUB,
            0,
            regs,
            mem,
        )
    }

    #[test]
    fn signed_int_to_string_truncates_high_register_bits() {
        let mut r = StubRegistry::with_builtins();
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 4096);
        for (value, expected) in [
            (0xface_feed_0000_0013u64, "19"),
            (0x1234_5678_ffff_ffffu64, "-1"),
            (0x80000000u64, "-2147483648"),
        ] {
            let mut regs = [0; 31];
            regs[0] = value;
            regs[8] = OBJECT;
            assert_eq!(
                r.dispatch_fp(
                    "__ZNSt3__19to_stringEi",
                    [value, 0, 0, 0, 0, 0, 0, 0],
                    [0; 8],
                    0,
                    STUB,
                    0,
                    regs,
                    &mut m
                ),
                Some(StubOutcome::Return(OBJECT))
            );
            assert_eq!(read(&m, OBJECT).unwrap(), expected.as_bytes());
        }
    }
    #[test]
    fn zero_and_unsigned_max_build_exact_nul_terminated_inline_objects() {
        let mut reg = StubRegistry::with_builtins();
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        for (value, expected) in [(0, b"0".as_slice()), (u64::MAX, b"18446744073709551615")] {
            mem.write_bytes(OBJECT - 1, &[0xff; 26]).unwrap();
            assert!(matches!(
                call(&mut reg, &mut mem, value, OBJECT),
                Some(StubOutcome::Return(_))
            ));
            let repr = mem.read_array::<24>(OBJECT).unwrap();
            assert_eq!(repr[23] as usize, expected.len());
            assert_eq!(&repr[..expected.len()], expected);
            assert_eq!(repr[expected.len()], 0);
            assert_eq!(mem.read_array::<1>(OBJECT - 1).unwrap(), [0xff]);
            assert_eq!(mem.read_array::<1>(OBJECT + 24).unwrap(), [0xff]);
        }
    }

    #[test]
    fn imported_arm64_call_uses_x8_and_never_frees_old_contents() {
        let mut reg = StubRegistry::with_builtins();
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        mem.write_u32(ENTRY, 0xaa01_03e8).unwrap(); // mov x8, x1
        mem.write_u32(ENTRY + 4, 0xd61f_0040).unwrap(); // br x2
        let allocation = match reg.dispatch("malloc", [32, 0, 0, 0, 0, 0, 0, 0], 0, 0, 0, &mut mem)
        {
            Some(StubOutcome::Return(p)) if p >= HEAP_BASE => p,
            other => panic!("guest malloc failed: {other:?}"),
        };
        // Raw storage looks like a live long record, but it does not own it:
        // construction cannot read or destroy these bytes as an existing object.
        mem.write_u64(OBJECT, allocation).unwrap();
        mem.write_u64(OBJECT + 8, 24).unwrap();
        mem.write_u64(OBJECT + 16, (1 << 63) | 32).unwrap();
        let imports = vec![ResolvedImport {
            name: SYMBOL.into(),
            library: None,
            stub_addr: STUB,
            known: true,
        }];
        let mut m = Machine::new(CpuState::new(ENTRY, 0x1f00), mem, reg, imports);
        assert!(m
            .call_guest_callback(ENTRY, &[1 << 63, OBJECT, STUB], &[], 32)
            .is_ok());
        assert_eq!(&read(&m.memory, OBJECT).unwrap(), b"9223372036854775808");
        let next = m
            .stubs
            .dispatch("malloc", [32, 0, 0, 0, 0, 0, 0, 0], 0, 0, 0, &mut m.memory);
        assert!(matches!(next, Some(StubOutcome::Return(p)) if p >= HEAP_BASE && p != allocation));
    }

    #[test]
    fn invalid_hidden_storage_does_not_partially_construct() {
        let mut reg = StubRegistry::with_builtins();
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        mem.write_bytes(0x1ff0, &[0xaa; 16]).unwrap();
        assert_eq!(
            call(&mut reg, &mut mem, 7, 0x1ff0),
            Some(StubOutcome::Exit(134))
        );
        assert_eq!(mem.read_array::<16>(0x1ff0).unwrap(), [0xaa; 16]);
    }
}

#[cfg(test)]
mod resize_tests {
    use super::*;

    const RESIZE: &str =
        "__ZNSt3__112basic_stringIcNS_11char_traitsIcEENS_9allocatorIcEEE6resizeEmc";
    const OBJECT: u64 = 0x1000;

    fn fixture() -> (StubRegistry, GuestMemory) {
        let reg = StubRegistry::with_builtins();
        let mut mem = GuestMemory::new();
        mem.map_region(OBJECT, 24);
        mem.map_region(HEAP_BASE, HEAP_SIZE);
        mem.write_bytes(OBJECT, &[0x61, 0, 0xff]).unwrap();
        mem.write_bytes(OBJECT + 23, &[3]).unwrap();
        (reg, mem)
    }

    fn call(
        reg: &mut StubRegistry,
        mem: &mut GuestMemory,
        len: u64,
        fill: u64,
    ) -> Option<StubOutcome> {
        reg.dispatch(RESIZE, [OBJECT, len, fill, 0, 0, 0, 0, 0], 0, 0, 0, mem)
    }

    #[test]
    fn append_count_and_char_crosses_inline_capacity() {
        let (mut reg, mut mem) = fixture();
        let symbol = "__ZNSt3__112basic_stringIcNS_11char_traitsIcEENS_9allocatorIcEEE6appendEmc";
        let args = [OBJECT, 20, b'/' as u64, 0, 0, 0, 0, 0];
        assert_eq!(
            reg.dispatch(symbol, args, 0, 0, 0, &mut mem),
            Some(StubOutcome::Return(OBJECT))
        );
        let data = read(&mem, OBJECT).unwrap();
        assert_eq!(&data[..3], &[0x61, 0, 0xff]);
        assert_eq!(&data[3..], &[b'/'; 20]);
    }

    #[test]
    fn short_growth_preserves_nul_and_non_utf8_then_appends_the_fill_byte() {
        let (mut reg, mut mem) = fixture();
        assert_eq!(
            call(&mut reg, &mut mem, 6, 0x1ba),
            Some(StubOutcome::Return(0))
        );
        assert_eq!(
            mem.read_bytes(OBJECT, 7).unwrap(),
            [0x61, 0, 0xff, 0xba, 0xba, 0xba, 0]
        );
        assert_eq!(mem.read_bytes(OBJECT + 23, 1).unwrap(), [6]);
    }

    #[test]
    fn growth_across_the_inline_boundary_and_shrink_preserve_the_logical_bytes() {
        let (mut reg, mut mem) = fixture();
        assert_eq!(
            call(&mut reg, &mut mem, 25, 0x42),
            Some(StubOutcome::Return(0))
        );
        assert_eq!(mem.read_u64(OBJECT + 8).unwrap(), 25);
        assert!(mem.read_u64(OBJECT + 16).unwrap() >= (1 << 63) + 26);
        let data = mem.read_u64(OBJECT).unwrap();
        assert!(data >= HEAP_BASE && mem.is_mapped(data, 26));
        let mut expected = vec![0x61, 0, 0xff];
        expected.extend([0x42; 22]);
        expected.push(0);
        assert_eq!(mem.read_bytes(data, 26).unwrap(), expected);

        assert_eq!(
            call(&mut reg, &mut mem, 2, 0xfe),
            Some(StubOutcome::Return(0))
        );
        assert_eq!(mem.read_u64(OBJECT).unwrap(), data);
        assert_eq!(mem.read_u64(OBJECT + 8).unwrap(), 2);
        assert_eq!(mem.read_bytes(data, 3).unwrap(), [0x61, 0, 0]);

        assert_eq!(call(&mut reg, &mut mem, 8, 0), Some(StubOutcome::Return(0)));
        assert_eq!(mem.read_u64(OBJECT).unwrap(), data);
        assert_eq!(mem.read_u64(OBJECT + 8).unwrap(), 8);
        assert_eq!(
            mem.read_bytes(data, 9).unwrap(),
            [0x61, 0, 0, 0, 0, 0, 0, 0, 0]
        );

        assert_eq!(
            call(&mut reg, &mut mem, 7003, 0xd3),
            Some(StubOutcome::Return(0))
        );
        let replacement = mem.read_u64(OBJECT).unwrap();
        assert_ne!(replacement, data);
        assert_eq!(mem.read_u64(OBJECT + 8).unwrap(), 7003);
        assert_eq!(
            mem.read_bytes(replacement, 10).unwrap(),
            [0x61, 0, 0, 0, 0, 0, 0, 0, 0xd3, 0xd3]
        );
        assert_eq!(
            mem.read_bytes(replacement + 7001, 3).unwrap(),
            [0xd3, 0xd3, 0]
        );
        assert_eq!(
            reg.dispatch("malloc", [26, 0, 0, 0, 0, 0, 0, 0], 0, 0, 0, &mut mem),
            Some(StubOutcome::Return(data))
        );
    }

    #[test]
    fn oversized_resize_does_not_change_the_original_string() {
        let (mut reg, mut mem) = fixture();
        let before = mem.read_bytes(OBJECT, 24).unwrap();
        assert_eq!(
            call(&mut reg, &mut mem, u64::MAX, 0),
            Some(StubOutcome::Exit(134))
        );
        assert_eq!(mem.read_bytes(OBJECT, 24).unwrap(), before);
    }
}

#[cfg(test)]
mod substring_tests {
    use super::*;
    const SRC: u64 = 0x1000;
    const DST: u64 = 0x1080;
    fn fixture() -> (GuestMemory, Mutex<HeapState>) {
        let mut mem = GuestMemory::new();
        mem.map_region(SRC, 0x1000);
        mem.map_region(HEAP_BASE, HEAP_SIZE);
        (mem, Mutex::new(HeapState::new()))
    }

    #[test]
    fn substring_copies_requested_bytes_and_preserves_binary_data() {
        let (mut mem, heap) = fixture();
        let data: Vec<u8> = (0..9000).map(|i| i as u8).collect();
        assign(&mut mem, &mut heap.lock().unwrap(), SRC, &data).unwrap();
        let source = mem.read_u64(SRC).unwrap();
        let mut registry = StubRegistry::with_builtins();
        const SYMBOL: &str =
            "__ZNSt3__112basic_stringIcNS_11char_traitsIcEENS_9allocatorIcEEEC2ERKS5_mmRKS4_";
        let call = |r: &mut StubRegistry, m: &mut GuestMemory, p, n| {
            r.dispatch(SYMBOL, [DST, SRC, p, n, 0, 0, 0, 0], 0, 0, 0, m)
        };
        assert_eq!(
            call(&mut registry, &mut mem, 4090, 22),
            Some(StubOutcome::Return(DST))
        );
        assert_eq!(read(&mem, DST).unwrap(), &data[4090..4112]);
        // Use the fixture's shared heap for allocating another long string.
        assert_eq!(
            construct_substring(&mut mem, &heap, DST, SRC, 8975, u64::MAX),
            Some(())
        );
        assert_eq!(read(&mem, DST).unwrap(), &data[8975..]);
        let result = mem.read_u64(DST).unwrap();
        assert_ne!(source, result);
        assert_eq!(mem.read_u8(result + 25).unwrap(), 0);
        assert_eq!(read(&mem, SRC).unwrap(), data);
        assert_eq!(
            call(&mut registry, &mut mem, 9001, 0),
            Some(StubOutcome::Return(0))
        );
        assert_eq!(mem.read_u64(DST).unwrap(), result);
        heap.lock().unwrap().free(result);
        assert_eq!(
            call(&mut registry, &mut mem, 9000, u64::MAX),
            Some(StubOutcome::Return(DST))
        );
        assert_eq!(mem.read_array::<24>(DST).unwrap(), [0; 24]);
    }

    #[test]
    fn substring_alias_and_invalid_ranges_preserve_original_behavior() {
        let (mut mem, heap) = fixture();
        let data = [b'A', 0, 0xff, b'Z'];
        mem.write_bytes(SRC, &short_repr(&data).unwrap()).unwrap();
        assert_eq!(
            construct_substring(&mut mem, &heap, SRC + 2, SRC, 1, 3),
            Some(())
        );
        assert_eq!(read(&mem, SRC + 2).unwrap(), &data[1..]);

        mem.write_bytes(SRC, &[0; 24]).unwrap();
        mem.write_u64(SRC, 0x1ffc).unwrap();
        mem.write_u64(SRC + 8, 24).unwrap();
        mem.write_u64(SRC + 16, (1 << 63) | 32).unwrap();
        mem.write_bytes(DST, &[0x55; 24]).unwrap();
        assert_eq!(construct_substring(&mut mem, &heap, DST, SRC, 0, 1), None);
        assert_eq!(construct_substring(&mut mem, &heap, DST, SRC, 24, 0), None);
        assert_eq!(mem.read_array::<24>(DST).unwrap(), [0x55; 24]);
    }

    #[test]
    fn short_result_from_long_string_preserves_binary_tail_sparse_bytes_and_aliases() {
        for tail in 0..=23_u64 {
            for count in [0, 1, 4, 12, 22, u64::MAX] {
                for dst_case in 0..3 {
                    let cases = [false, true].map(|fast| {
                        let (mut mem, heap) = fixture();
                        mem.fast_string_paths = fast;
                        let addr = 0x4000;
                        mem.map_region(addr, 0x1010);
                        let raw = [0xff, 0x00, 0xd3, 0x0d].repeat(8);
                        let base = addr + 0xfe8;
                        mem.write_u64(SRC, base).unwrap();
                        mem.write_u64(SRC + 8, 40).unwrap();
                        mem.write_u64(SRC + 16, (1 << 63) | 64).unwrap();
                        mem.write_bytes(base, &raw).unwrap();
                        let dst = [DST, SRC, base + 4][dst_case];
                        let result =
                            construct_substring(&mut mem, &heap, dst, SRC, 40 - tail, count);
                        (
                            result,
                            mem.read_bytes(dst, 24).ok(),
                            mem.read_bytes(base, 40).ok(),
                        )
                    });
                    assert_eq!(
                        cases[0], cases[1],
                        "tail={tail} count={count} dst={dst_case}"
                    );
                }
            }
        }
    }
}

#[test]
fn shared_weak_lock_cannot_revive_expired_objects() {
    let mut reg = StubRegistry::with_builtins();
    let mut mem = GuestMemory::new();
    mem.map_region(0x1000, 4096);
    let args = [0x1000, 0, 0, 0, 0, 0, 0, 0];
    let lock = "__ZNSt3__119__shared_weak_count4lockEv";
    let release = "__ZNSt3__119__shared_weak_count14__release_weakEv";
    assert_eq!(
        reg.dispatch(lock, args, 0, 0, 0, &mut mem),
        Some(StubOutcome::Return(0x1000))
    );
    assert_eq!(mem.read_u64(0x1008).unwrap(), 1);
    mem.write_u64(0x1008, u64::MAX).unwrap();
    assert_eq!(
        reg.dispatch(lock, args, 0, 0, 0, &mut mem),
        Some(StubOutcome::Return(0))
    );
    mem.write_u64(0x1010, 1).unwrap();
    mem.write_u64(0x1000, 0x1100).unwrap();
    mem.write_u64(0x1118, 0x1200).unwrap();
    assert_eq!(
        reg.dispatch(release, args, 0, 0, 0, &mut mem),
        Some(StubOutcome::Return(0))
    );
    let Some(StubOutcome::GuestCallback(cb)) = reg.dispatch(release, args, 0, 0, 0, &mut mem)
    else {
        panic!("no destructor")
    };
    assert_eq!((cb.addr, cb.args[0]), (0x1200, 0x1000));
}

#[test]
fn narrow_streambuf_ctor_initializes_reused_storage_without_touching_derived_fields() {
    let mut reg = StubRegistry::with_builtins();
    let mut mem = GuestMemory::new();
    mem.map_region(0x1000, 0x1000);
    mem.write_bytes(0x1100, &[0x7f; 96]).unwrap();
    let result = reg.dispatch(
        "__ZNSt3__115basic_streambufIcNS_11char_traitsIcEEEC2Ev",
        [0x1100, 0, 0, 0, 0, 0, 0, 0],
        0,
        0,
        0,
        &mut mem,
    );
    assert_eq!(result, Some(StubOutcome::Return(0x1100)));
    assert_eq!(mem.read_bytes(0x1100, 64).unwrap(), vec![0; 64]);
    assert_eq!(mem.read_bytes(0x1140, 32).unwrap(), vec![0x7f; 32]);
}

#[cfg(test)]
mod stringbuf_cursor_tests {
    use super::*;
    #[test]
    fn linked_str_reads_complete_path_after_growth_and_overwrite() {
        let mut reg = StubRegistry::with_builtins();
        let mut mem = GuestMemory::new();
        let b = 0x1000;
        let input = 0x1200;
        mem.map_region(b, 4096);
        mem.map_region(HEAP_BASE, HEAP_SIZE);
        mem.write_u32(b + 96, 0x18).unwrap();
        let sym = "__ZNSt3__115basic_streambufIcNS_11char_traitsIcEEE6xsputnEPKcl";
        for part in ["Configs/", "mission_system/", "mission_level_system_1.json"] {
            mem.write_bytes(input, part.as_bytes()).unwrap();
            assert_eq!(
                reg.dispatch(
                    sym,
                    [b, input, part.len() as u64, 0, 0, 0, 0, 0],
                    0,
                    0,
                    0,
                    &mut mem
                ),
                Some(StubOutcome::Return(part.len() as u64))
            );
        }
        let pbase = mem.read_u64(b + 40).unwrap();
        let pptr = mem.read_u64(b + 48).unwrap();
        let high = mem.read_u64(b + 88).unwrap();
        assert_eq!(pptr, high);
        assert_eq!(mem.read_u64(b + 56).unwrap(), high);
        assert_eq!(
            mem.read_bytes(pbase, (high - pbase) as usize).unwrap(),
            b"Configs/mission_system/mission_level_system_1.json"
        );
        assert_eq!(mem.read_u64(b + 16).unwrap(), pbase);
        assert_eq!(mem.read_u64(b + 32).unwrap(), high);
        mem.write_u64(b + 48, pbase).unwrap();
        mem.write_bytes(input, b"configs").unwrap();
        assert_eq!(
            reg.dispatch(sym, [b, input, 7, 0, 0, 0, 0, 0], 0, 0, 0, &mut mem),
            Some(StubOutcome::Return(7))
        );
        let base = mem.read_u64(b + 40).unwrap();
        let end = mem.read_u64(b + 88).unwrap();
        assert_eq!(
            mem.read_bytes(base, (end - base) as usize).unwrap(),
            b"configs/mission_system/mission_level_system_1.json"
        );
        assert_eq!(mem.read_u64(b + 48).unwrap(), base + 7);
    }
}

#[cfg(test)]
mod explicit_string_compare_tests {
    use super::*;
    #[test]
    fn compares_counted_bytes_without_nul_termination() {
        let mut r = StubRegistry::with_builtins();
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 0x1000);
        m.write_bytes(0x1000, &short_repr(b"xxget_Item").unwrap())
            .unwrap();
        m.write_bytes(0x1100, b"set_Item\0").unwrap();
        let sym =
            "__ZNKSt3__112basic_stringIcNS_11char_traitsIcEENS_9allocatorIcEEE7compareEmmPKcm";
        let a = [0x1000, 2, 8, 0x1100, 8, 0, 0, 0];
        assert_eq!(
            r.dispatch(sym, a, 0, 0, 0, &mut m),
            Some(StubOutcome::Return(u32::MAX as u64))
        );
        m.write_bytes(0x1100, b"get_Item!").unwrap();
        assert_eq!(
            r.dispatch(sym, a, 0, 0, 0, &mut m),
            Some(StubOutcome::Return(0))
        );
        m.write_bytes(0x1000, &short_repr(b"a\0b").unwrap())
            .unwrap();
        m.write_bytes(0x1100, b"a\0c").unwrap();
        assert_eq!(
            r.dispatch(sym, [0x1000, 0, 3, 0x1100, 3, 0, 0, 0], 0, 0, 0, &mut m),
            Some(StubOutcome::Return(u32::MAX as u64))
        );
    }
}

#[cfg(test)]
mod large_c_string_tests {
    use super::*;
    #[test]
    fn copies_and_counts_complete_large_c_strings_without_lossy_conversion() {
        let mut r = StubRegistry::with_builtins();
        let mut m = GuestMemory::new();
        let n = 12 * 1024 * 1024;
        let src = 0x10000;
        let dst = 0x1000;
        m.map_region(dst, 4096);
        m.map_region(src, n as u64 + 1);
        m.map_region(HEAP_BASE, HEAP_SIZE);
        let mut data = vec![b'a'; n];
        data[n - 2] = 0xff;
        data[n - 1] = b'z';
        m.write_bytes(src, &data).unwrap();
        m.write_bytes(src + n as u64, &[0]).unwrap();
        assert_eq!(
            r.dispatch("strlen", [src, 0, 0, 0, 0, 0, 0, 0], 0, 0, 0, &mut m),
            Some(StubOutcome::Return(n as u64))
        );
        let sym = "__ZNSt3__112basic_stringIcNS_11char_traitsIcEENS_9allocatorIcEEE6assignEPKc";
        assert_eq!(
            r.dispatch(sym, [dst, src, 0, 0, 0, 0, 0, 0], 0, 0, 0, &mut m),
            Some(StubOutcome::Return(dst))
        );
        assert_eq!(m.read_u64(dst + 8).unwrap(), n as u64);
        let ptr = m.read_u64(dst).unwrap();
        assert_eq!(
            m.read_bytes(ptr + n as u64 - 2, 3).unwrap(),
            vec![0xff, b'z', 0]
        );
    }
}
