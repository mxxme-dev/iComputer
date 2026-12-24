//! Checked native equivalent of the guest's 8-bit texture enlargement path.
//! Unknown code, packed/multibyte channels, downscaling or overlapping buffers
//! retain ordinary ARM execution. The guest texture data is never substituted.
use wineglass_runtime::{CpuState, GuestMemory, Machine};

pub(super) const SITE: u64 = 0x10228693c;
const WORD: u32 = 0x97fffc12;

pub(super) fn enabled(machine: &Machine) -> bool {
    let mem = &machine.memory;
    let valid = std::env::var_os("WINEGLASS_DISABLE_FAST_TEXTURE_SCALE").is_none()
        && mem.read_u32(SITE).ok() == Some(WORD)
        && [
            (0x102285984, 0x2f0, 0x217bd6d5), // Rescale
            (0x102285c74, 0x484, 0x15f27b27), // ScaleRow
            (0x1022860f8, 0xbc, 0x59440dc0),  // WriteRow
            (0x1022752e4, 0x1fc, 0xcc88026f), // SwapBetweenBigEndian
            (0x102276f44, 0x20, 0xbbd0d6c3),  // GetBitsPerPixel
        ]
        .iter()
        .all(|&(addr, len, crc)| {
            mem.read_bytes(addr, len)
                .is_ok_and(|bytes| crc32fast::hash(&bytes) == crc)
        });
    if valid {
        eprintln!("[wineglass:runtime] enabled verified texture scaling fast path");
    }
    valid
}

#[derive(Clone, Copy, Default)]
struct Channel {
    offset: usize,
    mask: u8,
    active: bool,
}

struct Scale {
    sw: usize,
    sh: usize,
    dw: usize,
    dh: usize,
    stride: usize,
    channels: [Channel; 4],
    reverse: bool,
}
impl Scale {
    fn sample(&self, src: &[u8], x: usize, k: usize) -> u32 {
        let c = self.channels[k];
        if c.active {
            u32::from(src[x * self.stride + c.offset] & c.mask) << 24
        } else {
            0
        }
    }

    fn row(&self, src: &[u8], dst: &mut [u32]) {
        if self.sw == self.dw {
            for (x, pixel) in dst.chunks_exact_mut(4).enumerate() {
                for (k, out) in pixel.iter_mut().enumerate() {
                    *out = self.sample(src, x, k);
                }
            }
        } else {
            let step = ((self.sw as u32) << 16) / self.dw as u32;
            for k in 0..4 {
                // Use the guest's state machine rather than conventional edge
                // clamping: its horizontal last interval retains the pair.
                let mut prev = 0;
                let mut cur = self.sample(src, 0, k);
                let mut pos = 0u32;
                for out in dst.chunks_exact_mut(4) {
                    let frac = pos & 0xffff;
                    let next = (pos >> 16) as usize + 1;
                    if frac < step && next < self.sw {
                        prev = cur;
                        cur = self.sample(src, next, k);
                    }
                    out[k] = blend(prev, cur, frac);
                    pos += step;
                }
            }
        }
    }

    fn write_row(&self, dst: &mut [u8], a: &[u32], b: &[u32], frac: u32) {
        for (x, pixel) in dst.chunks_exact_mut(self.stride).enumerate() {
            for (k, c) in self.channels.iter().enumerate() {
                if c.active {
                    let i = x * 4 + k;
                    let v = (blend(a[i], b[i], frac) >> 24) as u8;
                    pixel[c.offset] = (pixel[c.offset] & !c.mask) | (v & c.mask);
                }
            }
            if self.reverse {
                pixel.reverse();
            }
        }
    }
}

#[inline]
fn blend(a: u32, b: u32, frac: u32) -> u32 {
    ((u64::from(a) * u64::from(0x10000 - frac) + u64::from(b) * u64::from(frac) + 0x8000) >> 16)
        as u32
}

fn span(addr: u64, len: usize) -> Option<(u64, u64)> {
    if addr == 0 || len == 0 {
        return None;
    }
    Some((addr, addr.checked_add(len as u64)?))
}

fn rescale(mem: &mut GuestMemory, obj: u64, src: u64, dst: u64) -> Option<()> {
    let o = mem.read_bytes(obj, 0x78).ok()?;
    let u32_at = |n: usize| u32::from_le_bytes(o[n..n + 4].try_into().unwrap()) as usize;
    let u64_at = |n: usize| u64::from_le_bytes(o[n..n + 8].try_into().unwrap());
    let sw = u32_at(0x30);
    let sh = u32_at(0x34);
    let dw = u32_at(0x38);
    let dh = u32_at(0x3c);
    let stride = u32_at(0x58);
    if sw == 0
        || sh == 0
        || dw < sw
        || dh < sh
        || dw > 4096
        || dh > 4096
        || !(1..=4).contains(&stride)
        || u32_at(0x5c) < dw * 2
    {
        return None;
    }
    let mut channels = [Channel::default(); 4];
    // The guest descriptors are six bytes each: byte count, byte offset,
    // then four masks. Accept only the one-byte channel extraction case.
    for (k, c) in channels.iter_mut().enumerate() {
        let off = 0x40 + k * 6;
        if o[off] > 1 {
            return None;
        }
        if o[off] == 1 {
            let offset = usize::from(o[off + 1]);
            if offset >= stride {
                return None;
            }
            *c = Channel {
                offset,
                mask: o[off + 2],
                active: true,
            };
        }
    }
    // A nontrivial endian conversion is only accepted for one-byte groups
    // spanning exactly the pixel. Then swapping is a simple byte reversal.
    let format = u16::from_le_bytes([o[2], o[3]]);
    let reverse = o[3] >= 16;
    if reverse && (((format >> 9) & 7) != 0 || usize::from((format >> 12) & 15) + 1 != stride) {
        return None;
    }
    // GetBitsPerPixel adds the descriptor bit widths; prove that the endian
    // scratch row length computed by ScaleRow is precisely sw * stride.
    let bit_count: usize = (0..4).map(|i| usize::from(o[4 + 2 * i])).sum();
    if bit_count != stride * 8 {
        return None;
    }
    let cfg = Scale {
        sw,
        sh,
        dw,
        dh,
        stride,
        channels,
        reverse,
    };
    let src_row = sw * stride;
    let dst_row = dw * stride;
    let src_len = src_row * sh;
    let dst_len = dst_row * dh;
    let rows = u64_at(0x60);
    let row_len = dw * 16;
    let endian = u64_at(0x70);
    let mut spans = vec![
        span(obj, 0x78)?,
        span(src, src_len)?,
        span(dst, dst_len)?,
        span(rows, row_len * 2)?,
    ];
    if reverse {
        if u32_at(0x68) < src_row {
            return None;
        }
        spans.push(span(endian, src_row)?);
    }
    // No guest writes until the entire operation has been validated.
    for (i, &(a, b)) in spans.iter().enumerate() {
        if !mem.is_mapped(a, b - a) || spans[..i].iter().any(|&(c, d)| a < d && c < b) {
            return None;
        }
    }
    let input = mem.read_bytes(src, src_len).ok()?;
    let mut output = mem.read_bytes(dst, dst_len).ok()?;
    let mut scratch = [vec![0u32; dw * 4], vec![0u32; dw * 4]];
    let mut dirty = [false; 2];
    let mut endian_row = vec![0u8; src_row];
    let mut load = |i: usize, slot: usize, scratch: &mut [Vec<u32>; 2]| {
        let data = &input[i * src_row..(i + 1) * src_row];
        let data = if reverse {
            endian_row.copy_from_slice(data);
            for p in endian_row.chunks_exact_mut(stride) {
                p.reverse();
            }
            &endian_row[..]
        } else {
            data
        };
        cfg.row(data, &mut scratch[slot]);
        dirty[slot] = true;
    };
    if sh == dh {
        for (y, out) in output.chunks_exact_mut(dst_row).enumerate() {
            load(y, 0, &mut scratch);
            cfg.write_row(out, &scratch[0], &scratch[0], 0);
        }
    } else {
        let step = ((sh as u32) << 16) / dh as u32;
        let mut pos = 0u32;
        let mut previous = 0;
        let mut current = 1;
        load(0, current, &mut scratch);
        for out in output.chunks_exact_mut(dst_row) {
            let frac = pos & 0xffff;
            let next = (pos >> 16) as usize + 1;
            if frac < step {
                if next < sh {
                    load(next, previous, &mut scratch);
                    std::mem::swap(&mut previous, &mut current);
                } else {
                    // Unlike horizontal enlargement, vertical clamps here.
                    previous = current;
                }
            }
            cfg.write_row(out, &scratch[previous], &scratch[current], frac);
            pos += step;
        }
    }
    for k in 0..2 {
        if dirty[k] {
            let bytes: Vec<u8> = scratch[k].iter().flat_map(|v| v.to_le_bytes()).collect();
            mem.write_bytes(rows + (row_len * k) as u64, &bytes).ok()?;
        }
    }
    if reverse {
        mem.write_bytes(endian, &endian_row).ok()?;
    }
    mem.write_bytes(dst, &output).ok()
}

pub(super) fn run(cpu: &mut CpuState, mem: &mut GuestMemory) -> bool {
    if rescale(mem, cpu.x[0], cpu.x[1], cpu.x[2]).is_some() {
        static ACCEPTED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = ACCEPTED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if n < 8 {
            let obj = cpu.x[0];
            let dim = |off| mem.read_u32(obj + off).unwrap_or(0);
            eprintln!(
                "[wineglass:runtime] native texture enlargement {}x{} -> {}x{}",
                dim(0x30),
                dim(0x34),
                dim(0x38),
                dim(0x3c)
            );
        }
        cpu.pc = cpu.x[30];
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(reverse: bool) -> GuestMemory {
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x4000);
        let mut o = [0u8; 0x78];
        if reverse {
            o[3] = 0x10;
        }
        o[4] = 8;
        o[6] = 8;
        o[0x30] = 2;
        o[0x34] = 2;
        o[0x38] = 4;
        o[0x3c] = 4;
        o[0x40] = 1;
        o[0x42] = 0xff;
        o[0x46] = 1;
        o[0x47] = 1;
        o[0x48] = 0xff;
        o[0x58] = 2;
        o[0x5c] = 8;
        o[0x60..0x68].copy_from_slice(&0x1800u64.to_le_bytes());
        o[0x68] = 4;
        o[0x70..0x78].copy_from_slice(&0x1900u64.to_le_bytes());
        mem.write_bytes(0x1000, &o).unwrap();
        mem.write_bytes(0x2000, &[10, 90, 30, 70, 50, 50, 70, 30])
            .unwrap();
        mem.write_bytes(0x3000, &[0xee; 32]).unwrap();
        mem
    }
    #[test]
    fn exact_enlargement_retains_horizontal_pair_and_clamps_vertical() {
        let mut m = fixture(false);
        assert!(rescale(&mut m, 0x1000, 0x2000, 0x3000).is_some());
        assert_eq!(
            m.read_bytes(0x3000, 32).unwrap(),
            [
                10, 90, 20, 80, 10, 90, 20, 80, 30, 70, 40, 60, 30, 70, 40, 60, 50, 50, 60, 40, 50,
                50, 60, 40, 50, 50, 60, 40, 50, 50, 60, 40
            ]
        );
        assert_eq!(m.read_u32(0x1800).unwrap(), 50u32 << 24);
        assert_eq!(m.read_u32(0x1840).unwrap(), 10u32 << 24);
        assert_eq!(
            m.read_bytes(0x2000, 8).unwrap(),
            [10, 90, 30, 70, 50, 50, 70, 30]
        );
    }
    #[test]
    fn endian_roundtrip_and_transactional_rejections() {
        let mut m = fixture(true);
        assert!(rescale(&mut m, 0x1000, 0x2000, 0x3000).is_some());
        let before = m.read_bytes(0x3000, 32).unwrap();
        assert_eq!(before[..8], [10, 90, 20, 80, 10, 90, 20, 80]);
        assert_eq!(m.read_bytes(0x1900, 4).unwrap(), [50, 50, 30, 70]);
        assert!(rescale(&mut m, 0x1000, 0x3000, 0x3001).is_none());
        assert_eq!(m.read_bytes(0x3000, 32).unwrap(), before);
        m.write_u32(0x1038, 1).unwrap();
        assert!(rescale(&mut m, 0x1000, 0x2000, 0x3000).is_none());
        assert_eq!(m.read_bytes(0x3000, 32).unwrap(), before);
    }
}
