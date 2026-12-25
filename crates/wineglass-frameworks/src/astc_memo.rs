//! Exact decoded-texture memoization for the verified Arm astcenc build.
//! Misses run the original decoder. Hits reuse its own previously completed
//! RGBA8 output; workers, bounds, block scheduling and completion still run.
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use wineglass_runtime::{CpuState, GuestMemory, Machine};

const BASE: u64 = 0x1_2000_0000;
const START: u64 = 0xfd7d00; // Unity job dispatch BL, after constructing the worker packet
const FINISH: u64 = 0xfd7d9c; // release pooled decoder, after jobs were joined
const PHYSICAL: u64 = 0x1a46e6c;
const SYMBOLIC: u64 = 0x1a46ea4;
const STORE: u64 = 0x1a46ec8;
const CHUNK_DONE: u64 = 0x1a46ee4;
const MAX_CONSTANTS: usize = 4096;
const WORKER: u64 = 0xfda298;
const UUID: [u8; 16] = [
    0x5f, 0x89, 0x21, 0x79, 0xcc, 0xad, 0x30, 0x91, 0x85, 0xbf, 0x4d, 0x98, 0x89, 0xd3, 0xfe, 0xf8,
];
const SUBWAY_UUID: [u8; 16] = [
    0xe8, 0xe6, 0xbc, 0x80, 0x63, 0xd4, 0x3a, 0xa7, 0xa8, 0x46, 0xa7, 0xcd, 0x39, 0x0e, 0x22, 0x1b,
];
const CROSSY_SITES: [u64; 6] = [START, FINISH, PHYSICAL, SYMBOLIC, STORE, CHUNK_DONE];
const SUBWAY_SITES: [u64; 6] = [
    0x1d3ad28, 0x1d3adc4, 0x252d944, 0x252d97c, 0x252d9a0, 0x252d9bc,
];
#[derive(Clone, Copy, PartialEq, Eq)]
enum Profile {
    Crossy,
    Subway,
}
impl Profile {
    fn sites(self) -> [u64; 6] {
        match self {
            Self::Crossy => CROSSY_SITES,
            Self::Subway => SUBWAY_SITES,
        }
    }
    fn site(self, pc: u64) -> Option<u64> {
        let off = pc.checked_sub(BASE)?;
        self.sites()
            .iter()
            .position(|&n| n == off)
            .map(|i| CROSSY_SITES[i])
    }
    fn worker(self) -> u64 {
        match self {
            Self::Crossy => WORKER,
            Self::Subway => 0x1d3d030,
        }
    }
    fn thread_offset(self) -> u64 {
        match self {
            Self::Crossy => 0x68,
            Self::Subway => 0x5c,
        }
    }
    fn completion_offset(self) -> u64 {
        match self {
            Self::Crossy => 0x104,
            Self::Subway => 0xf4,
        }
    }
    fn input_pointer(self, cpu: &CpuState, src: u64, idx: usize) -> Option<u64> {
        match self {
            Self::Crossy => src.checked_add(16 * idx as u64),
            Self::Subway => cpu.sp.checked_add(0xc0),
        }
    }
}
const MAGIC: &[u8; 8] = b"WGAC0001";
const HEADER: usize = 36;
const MIB: usize = 1024 * 1024;
const MAX_IN_FLIGHT: usize = 64 * MIB;
const DISK_LIMIT: u64 = 192 * 1024 * 1024;
const MAX_FILES: usize = 512;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Shape {
    w: usize,
    h: usize,
    b: usize,
    fp: u32,
}
impl Shape {
    fn new(w: u32, h: u32, b: u32) -> Option<Self> {
        if !(1..=2048).contains(&w) || !(1..=2048).contains(&h) || !matches!(b, 4 | 6) {
            return None;
        }
        Some(Self {
            w: w as _,
            h: h as _,
            b: b as _,
            fp: 0,
        })
    }
    fn nx(self) -> usize {
        self.w.div_ceil(self.b)
    }
    fn blocks(self) -> usize {
        self.nx() * self.h.div_ceil(self.b)
    }
    fn inputs(self) -> usize {
        self.blocks() * 16
    }
    fn outputs(self) -> usize {
        self.w * self.h * 4
    }
    fn file_len(self) -> usize {
        HEADER + self.inputs() + self.outputs()
    }
    fn path(self, root: &Path, crc: u32) -> PathBuf {
        root.join(format!(
            "{}-fp{:08x}-{}-{}-{}-{crc:08x}.wgac",
            env!("WINEGLASS_ASTC_CACHE_EPOCH"),
            self.fp,
            self.w,
            self.h,
            self.b
        ))
    }
    fn header(self, input_crc: u32, output_crc: u32) -> [u8; HEADER] {
        let mut h = [0; HEADER];
        h[..8].copy_from_slice(MAGIC);
        for (i, v) in [
            self.w as u32,
            self.h as u32,
            self.b as u32,
            self.inputs() as u32,
            self.outputs() as u32,
            input_crc,
            output_crc,
        ]
        .into_iter()
        .enumerate()
        {
            h[8 + 4 * i..12 + 4 * i].copy_from_slice(&v.to_le_bytes());
        }
        h
    }
}
fn disjoint(a: u64, n: usize, b: u64, k: usize) -> bool {
    a.checked_add(n as u64)
        .zip(b.checked_add(k as u64))
        .is_some_and(|(ae, be)| ae <= b || be <= a)
}
fn plain_dir(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.is_dir() && !is_link(&m))
}
fn is_link(m: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    m.file_type().is_symlink()
}
fn cached(root: &Path, s: Shape, src: &[u8], crc: u32) -> Option<Vec<u8>> {
    let path = s.path(root, crc);
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || is_link(&meta) || meta.len() != s.file_len() as u64 {
        return None;
    }
    let mut f = File::open(path).ok()?;
    let mut hdr = [0; HEADER];
    f.read_exact(&mut hdr).ok()?;
    let hash = u32::from_le_bytes(hdr[32..36].try_into().ok()?);
    if hdr != s.header(crc, hash) || src.len() != s.inputs() {
        return None;
    }
    // CRC is only an index. Require byte-for-byte identical compressed input.
    let mut scratch = [0; 8192];
    for ch in src.chunks(scratch.len()) {
        f.read_exact(&mut scratch[..ch.len()]).ok()?;
        if &scratch[..ch.len()] != ch {
            return None;
        }
    }
    let mut pixels = vec![0; s.outputs()];
    f.read_exact(&mut pixels).ok()?;
    if crc32fast::hash(&pixels) != hash || f.read(&mut scratch[..1]).ok()? != 0 {
        return None;
    }
    Some(pixels)
}
struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
fn publish(root: &Path, s: Shape, src: &[u8], rgba: &[u8], crc: u32) -> bool {
    if !plain_dir(root) || src.len() != s.inputs() || rgba.len() != s.outputs() {
        return false;
    }
    let path = s.path(root, crc);
    if fs::symlink_metadata(&path).is_ok() {
        return false;
    }
    // Use an OS-released lock: terminating a black-screen run cannot wedge the cache.
    let lock = root.join(".writer");
    if fs::symlink_metadata(&lock).is_ok_and(|m| !m.is_file() || is_link(&m)) {
        return false;
    }
    let Ok(lockfile) = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock)
    else {
        return false;
    };
    if lockfile.try_lock().is_err() || fs::symlink_metadata(&path).is_ok() {
        return false;
    }
    let Ok(entries) = fs::read_dir(root) else {
        return false;
    };
    let mut total = s.file_len() as u64;
    let mut count = 0;
    for row in entries {
        let Ok(item) = row else { return false };
        let Ok(m) = fs::symlink_metadata(item.path()) else {
            return false;
        };
        if !m.is_file() || is_link(&m) {
            return false;
        }
        count += 1;
        total = total.saturating_add(m.len());
        if total > DISK_LIMIT || count >= MAX_FILES {
            return false;
        }
    }
    let tmp = root.join(format!(".pending-{}", std::process::id()));
    let Ok(mut f) = OpenOptions::new().write(true).create_new(true).open(&tmp) else {
        return false;
    };
    let _tmp = Temp(tmp.clone());
    if f.write_all(&s.header(crc, crc32fast::hash(rgba))).is_err()
        || f.write_all(src).is_err()
        || f.write_all(rgba).is_err()
        || f.flush().is_err()
    {
        return false;
    }
    drop(f);
    // No incomplete entry is ever visible. The writer lock serializes publishers.
    fs::rename(tmp, path).is_ok()
}
#[derive(Copy, Clone, PartialEq, Eq, Hash)]
struct ConstantKey {
    b: u8,
    fp: u32,
    bytes: [u8; 16],
}
impl ConstantKey {
    fn from(s: Shape, input: &[u8], idx: usize) -> Option<Self> {
        if idx >= s.blocks() {
            return None;
        }
        let bytes: [u8; 16] = input.get(idx * 16..idx * 16 + 16)?.try_into().ok()?;
        // Only canonical LDR void-extent with all-ones 2D coordinates.
        // Other block encodings and HDR void-extent always run the guest.
        if bytes[..8] != [0xfc, 0xfd, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff] {
            return None;
        }
        Some(Self {
            b: s.b as u8,
            fp: s.fp,
            bytes,
        })
    }
}

/// Host LDR decoder for the exact ASTC worker ABI and default FP state
/// certified by install(). Unsupported block encodings fall back to the
/// original guest for the entire image. No native result enters disk cache.
fn native_rgba(s: Shape, input: &[u8]) -> Option<Vec<u8>> {
    if s.fp != 0 || input.len() != s.inputs() {
        return None;
    }
    use wineglass_astc_decode::{astc_decode_block, Footprint};
    let footprint = match s.b {
        4 => Footprint::ASTC_4X4,
        6 => Footprint::ASTC_6X6,
        _ => return None,
    };
    std::panic::catch_unwind(|| {
        let mut rgba = vec![0u8; s.outputs()];
        for (i, block) in input.chunks_exact(16).enumerate() {
            let block: &[u8; 16] = block.try_into().ok()?;
            // Only the canonical LDR void-extent encoding with replicated
            // 8-bit endpoints was verified. Reject HDR or unusual void
            // extent blocks even if the decoder otherwise accepts them.
            if u16::from_le_bytes([block[0], block[1]]) & 0x1ff == 0x1fc
                && (block[..8] != [0xfc, 0xfd, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]
                    || [8, 10, 12, 14].iter().any(|&p| block[p] != block[p + 1]))
            {
                return None;
            }
            let bx = (i % s.nx()) * s.b;
            let by = (i / s.nx()) * s.b;
            let mut written = 0usize;
            if !astc_decode_block(block, footprint, |x, y, color| {
                let xx = bx + x as usize;
                let yy = by + y as usize;
                if xx < s.w && yy < s.h {
                    let at = (yy * s.w + xx) * 4;
                    rgba[at..at + 4].copy_from_slice(&color);
                    written += 1;
                }
            }) || written != (s.w - bx).min(s.b) * (s.h - by).min(s.b)
            {
                return None;
            }
        }
        Some(rgba)
    })
    .ok()
    .flatten()
}
struct Sample {
    ctx: u64,
    idx: usize,
    key: ConstantKey,
}
struct Job {
    shape: Shape,
    image: u64,
    src: u64,
    dst: u64,
    input: Vec<u8>,
    crc: u32,
    cached: Option<Vec<u8>>,
    native: bool,
    owner_sp: u64,
    hit_blocks: usize,
    seen: Vec<u64>,
    input_proof: Vec<u64>,
    stores: usize,
    mode_ready: bool,
    constants: usize,
}
impl Job {
    fn header(mem: &GuestMemory, image: u64, s: Shape, dst: u64) -> bool {
        let Some(end) = image.checked_add(24) else {
            return false;
        };
        if end < image || !mem.is_mapped(image, 24) {
            return false;
        }
        mem.read_u32(image).ok() == Some(s.w as _)
            && mem.read_u32(image + 4).ok() == Some(s.h as _)
            && mem.read_u32(image + 8).ok() == Some(1)
            && mem.read_u32(image + 12).ok() == Some(0)
            && mem
                .read_u64(image + 16)
                .ok()
                .and_then(|p| mem.read_u64(p).ok())
                == Some(dst)
    }
    fn from_args(profile: Profile, cpu: &CpuState, mem: &GuestMemory) -> Option<(u64, Self)> {
        if cpu.x[1] != BASE + profile.worker()
            || !matches!(cpu.x[21], 130 | 134)
            || cpu.x[23] != 8
            || cpu.x[26] != 8
        {
            return None;
        }
        let args = cpu.x[2];
        if !mem.is_mapped(args, 32) {
            return None;
        }
        let ctx = mem.read_u64(args).ok()?;
        let src = mem.read_u64(args + 8).ok()?;
        let n = mem.read_u64(args + 16).ok()?;
        let image = mem.read_u64(args + 24).ok()?;
        if ctx == 0
            || src == 0
            || image == 0
            || !mem.is_mapped(ctx, 0x10c)
            || !mem.is_mapped(image, 24)
        {
            return None;
        }
        let b = if cpu.x[21] == 130 { 4 } else { 6 };
        if mem.read_u32(ctx).ok()? != 1
            || mem.read_u32(ctx + 8).ok()? != b
            || mem.read_u32(ctx + 12).ok()? != b
            || mem.read_u32(ctx + 16).ok()? != 1
        {
            return None;
        }
        let threads = mem.read_u32(ctx + profile.thread_offset()).ok()?;
        if !(1..=256).contains(&threads) || cpu.x[3] != u64::from(threads) {
            return None;
        }
        let s = Shape::new(mem.read_u32(image).ok()?, mem.read_u32(image + 4).ok()?, b)?;
        let dst = mem.read_u64(mem.read_u64(image + 16).ok()?).ok()?;
        if dst == 0
            || n != s.inputs() as u64
            || !Self::header(mem, image, s, dst)
            || !disjoint(src, s.inputs(), dst, s.outputs())
            || !mem.is_mapped(src, n)
            || !mem.is_mapped(dst, s.outputs() as u64)
        {
            return None;
        }
        if profile == Profile::Subway {
            let planes = mem.read_u64(image + 16).ok()?;
            // No output/input alias with caller job packet, context or image header.
            for (p, n) in [(args, 32), (ctx, 0x10c), (image, 24), (planes, 8)] {
                if !disjoint(p, n, dst, s.outputs()) || !disjoint(p, n, src, s.inputs()) {
                    return None;
                }
            }
        }
        let input = mem.read_bytes(src, s.inputs()).ok()?;
        let crc = crc32fast::hash(&input);
        Some((
            ctx,
            Self {
                shape: s,
                image,
                src,
                dst,
                input,
                crc,
                cached: None,
                native: false,
                owner_sp: cpu.sp,
                hit_blocks: 0,
                seen: vec![0; s.blocks().div_ceil(64)],
                input_proof: vec![0; s.blocks().div_ceil(64)],
                stores: 0,
                mode_ready: false,
                constants: 0,
            },
        ))
    }
    fn write_block(&self, i: usize, solid: Option<[u8; 4]>, mem: &mut GuestMemory) -> bool {
        let s = self.shape;
        if i >= s.blocks() || !mem.is_mapped(self.dst, s.outputs() as u64) {
            return false;
        }
        let mut line = [0u8; 6 * 4];
        if let Some(color) = solid {
            for pixel in line.chunks_exact_mut(4) {
                pixel.copy_from_slice(&color)
            }
        } else if !self.cached.as_ref().is_some_and(|p| p.len() == s.outputs()) {
            return false;
        }
        let x = (i % s.nx()) * s.b;
        let y = (i / s.nx()) * s.b;
        let cols = (s.w - x).min(s.b) * 4;
        for row in y..(y + s.b).min(s.h) {
            let at = (row * s.w + x) * 4;
            let bytes = if solid.is_some() {
                &line[..cols]
            } else {
                &self.cached.as_ref().unwrap()[at..at + cols]
            };
            if mem.write_bytes(self.dst + at as u64, bytes).is_err() {
                return false;
            }
        }
        true
    }
    fn mark_stored(&mut self, idx: usize) {
        let mask = 1u64 << (idx % 64);
        let v = &mut self.seen[idx / 64];
        if *v & mask == 0 {
            *v |= mask;
            self.stores += 1;
        }
    }
    fn sample_full_uniform(&self, i: usize, mem: &GuestMemory) -> Option<[u8; 4]> {
        let s = self.shape;
        if i >= s.blocks() {
            return None;
        }
        let x = (i % s.nx()) * s.b;
        let y = (i / s.nx()) * s.b;
        if x + s.b > s.w || y + s.b > s.h || !Self::header(mem, self.image, s, self.dst) {
            return None;
        }
        let mut first = None;
        for row in y..y + s.b {
            let at = (row * s.w + x) * 4;
            let bytes = mem.read_bytes(self.dst + at as u64, s.b * 4).ok()?;
            for px in bytes.chunks_exact(4) {
                let color: [u8; 4] = px.try_into().ok()?;
                if first.is_some_and(|c| c != color) {
                    return None;
                }
                first = Some(color);
            }
        }
        first
    }
}
struct Entry {
    ctx: u64,
    idx: usize,
    stage: u8,
    solid: bool,
}
struct Memo {
    profile: Profile,
    dir: PathBuf,
    record_only: bool,
    native_mode: bool,
    jobs: HashMap<u64, Job>,
    stages: HashMap<u64, Entry>,
    samples: HashMap<u64, Sample>,
    constants: HashMap<ConstantKey, [u8; 4]>,
    logs: u8,
}
impl Memo {
    fn finish_sample(&mut self, cpu: &CpuState, mem: &GuestMemory) {
        let Some(p) = self.samples.remove(&cpu.sp) else {
            return;
        };
        if p.ctx != cpu.x[23]
            || self.constants.len() >= MAX_CONSTANTS
            || self.constants.contains_key(&p.key)
        {
            return;
        }
        let Some(j) = self.jobs.get(&p.ctx) else {
            return;
        };
        if j.shape.fp != cpu.fp_control_register()
            || !mem
                .read_bytes(j.src + (p.idx * 16) as u64, 16)
                .is_ok_and(|b| b.as_slice() == &p.key.bytes[..])
        {
            return;
        }
        if let Some(color) = j.sample_full_uniform(p.idx, mem) {
            self.constants.insert(p.key, color);
        }
    }
    fn note(&mut self, mark: &str, s: Shape) {
        if self.logs < 64 {
            self.logs += 1;
            eprintln!(
                "[astc-cache] {mark}: {}x{} ASTC{}x{} -> RGBA8",
                s.w, s.h, s.b, s.b
            );
        }
    }
    fn on_call(&mut self, pc: u64, cpu: &mut CpuState, mem: &mut GuestMemory) -> bool {
        let Some(site) = self.profile.site(pc) else {
            return false;
        };
        match site {
            START => {
                // The caller schedules, waits, resets and recycles its own context.
                if self.jobs.len() >= 4 {
                    return false;
                }
                let Some((ctx, j)) = Job::from_args(self.profile, cpu, mem) else {
                    return false;
                };
                let active: usize = self.jobs.values().map(|v| v.shape.file_len()).sum();
                if self.jobs.contains_key(&ctx) || active + j.shape.file_len() > MAX_IN_FLIGHT {
                    return false;
                }
                self.jobs.insert(ctx, j);
                false
            }
            FINISH => {
                let ctx = cpu.x[2];
                if !self.jobs.get(&ctx).is_some_and(|j| j.owner_sp == cpu.sp) {
                    return false;
                }
                let j = self.jobs.remove(&ctx).unwrap();
                self.stages.retain(|_, v| v.ctx != ctx);
                self.samples.retain(|_, v| v.ctx != ctx);
                let n = j.shape.blocks() as u32;
                // This point is before the pool reset but after the Unity wait.
                // All blocks must actually have completed; incomplete images
                // (e.g. unsupported startup workers) never enter the cache.
                if mem.read_u32(ctx + self.profile.completion_offset()).ok() != Some(n)
                    || mem
                        .read_u32(ctx + self.profile.completion_offset() + 4)
                        .ok()
                        != Some(n)
                    || !Job::header(mem, j.image, j.shape, j.dst)
                    || mem.read_bytes(j.src, j.shape.inputs()).ok().as_deref() != Some(&j.input[..])
                {
                    return false;
                }
                if j.constants > 0 && self.logs < 64 {
                    self.logs += 1;
                    eprintln!("[astc-cache] reused {} of {} blocks via verified constant pixels for {}x{} ASTC{}x{}",j.constants,n,j.shape.w,j.shape.h,j.shape.b,j.shape.b);
                }
                if j.cached.is_some() {
                    if j.hit_blocks == n as usize {
                        self.note(
                            if j.native {
                                "native decoded, guest scheduling preserved"
                            } else {
                                "replayed"
                            },
                            j.shape,
                        )
                    }
                } else if j.stores == n as usize {
                    if let Ok(p) = mem.read_bytes(j.dst, j.shape.outputs()) {
                        if publish(&self.dir, j.shape, &j.input, &p, j.crc) {
                            self.note(
                                if j.constants == 0 {
                                    "recorded guest output"
                                } else {
                                    "recorded verified block output"
                                },
                                j.shape,
                            )
                        }
                    }
                }
                false
            }
            PHYSICAL => {
                self.finish_sample(cpu, mem);
                self.stages.remove(&cpu.sp);
                let ctx = cpu.x[23];
                let Some(j) = self.jobs.get_mut(&ctx) else {
                    return false;
                };
                let fp = cpu.fp_control_register();
                if !j.mode_ready {
                    j.mode_ready = true;
                    j.shape.fp = fp;
                    if !self.record_only {
                        j.cached = cached(&self.dir, j.shape, &j.input, j.crc);
                        if j.cached.is_none() && self.native_mode {
                            j.cached = native_rgba(j.shape, &j.input);
                            j.native = j.cached.is_some();
                        }
                    }
                }
                let idx = cpu.x[21] as usize;
                // Subway's physical decoder receives a stack copy of the input block.
                // Certify both the copy and original source against the exact recorded
                // bytes, even while recording; no unverified store can enter the cache.
                if self.profile == Profile::Subway {
                    if idx < j.shape.blocks() {
                        j.input_proof[idx / 64] &= !(1u64 << (idx % 64));
                    }
                    if fp != j.shape.fp
                        || idx >= j.shape.blocks()
                        || cpu.x[24] != j.src
                        || cpu.x[20] != (16 * idx) as u64
                        || cpu.x[28].checked_add(8).is_none()
                        || mem.read_u64(cpu.x[28]).ok() != Some(1u64 << 32)
                        || mem.read_u64(cpu.x[28] + 8).ok() != Some((3u64 << 32) | 2)
                        || !disjoint(cpu.sp, 0xbd0, j.dst, j.shape.outputs())
                        || !disjoint(cpu.sp, 0xbd0, j.src, j.shape.inputs())
                        || !disjoint(cpu.x[28], 16, j.dst, j.shape.outputs())
                        || !disjoint(cpu.x[28], 16, j.src, j.shape.inputs())
                        || Some(cpu.x[1]) != self.profile.input_pointer(cpu, j.src, idx)
                        || cpu.x[25] != (idx % j.shape.nx()) as u64
                        || cpu.x[26] != (idx / j.shape.nx()) as u64
                        || cpu.x[27] != 0
                        || cpu.sp.checked_add(0x40).and_then(|a| mem.read_u64(a).ok())
                            != Some(j.image)
                        || !Job::header(mem, j.image, j.shape, j.dst)
                    {
                        return false;
                    }
                    let i = idx * 16;
                    if mem.read_bytes(cpu.x[1], 16).ok().as_deref() != Some(&j.input[i..i + 16])
                        || mem.read_bytes(j.src + i as u64, 16).ok().as_deref()
                            != Some(&j.input[i..i + 16])
                    {
                        return false;
                    }
                    j.input_proof[idx / 64] |= 1u64 << (idx % 64);
                }
                if self.record_only || fp != j.shape.fp {
                    return false;
                }
                let solid = if j.cached.is_some() {
                    None
                } else {
                    if self.profile == Profile::Subway {
                        return false;
                    }
                    let Some(key) = ConstantKey::from(j.shape, &j.input, idx) else {
                        return false;
                    };
                    let Some(color) = self.constants.get(&key) else {
                        return false;
                    };
                    Some(*color)
                };
                if idx >= j.shape.blocks()
                    || cpu.x[24] != j.src
                    || Some(cpu.x[1]) != self.profile.input_pointer(cpu, j.src, idx)
                    || cpu.x[25] != (idx % j.shape.nx()) as u64
                    || cpu.x[26] != (idx / j.shape.nx()) as u64
                    || cpu.x[27] != 0
                    || cpu.sp.checked_add(0x40).and_then(|a| mem.read_u64(a).ok()) != Some(j.image)
                    || !Job::header(mem, j.image, j.shape, j.dst)
                {
                    return false;
                }
                let i = idx * 16;
                if mem.read_bytes(cpu.x[1], 16).ok().as_deref() != Some(&j.input[i..i + 16]) {
                    return false;
                }
                if !j.write_block(idx, solid, mem) {
                    return false;
                }
                // The exact caller performs three void pure-block calls in order;
                // it never reads their scratch outputs outside that triplet.
                // No scheduler counters or CPU control transfers are modified.
                self.stages.insert(
                    cpu.sp,
                    Entry {
                        ctx,
                        idx,
                        stage: 1,
                        solid: solid.is_some(),
                    },
                );
                true
            }
            SYMBOLIC | STORE => {
                let Some(e) = self.stages.get_mut(&cpu.sp) else {
                    // Record only if each distinct original store actually ran with this
                    // worker's exact FP control, plane, identity swizzle, and coordinates.
                    if site == STORE {
                        if let Some(j) = self.jobs.get_mut(&cpu.x[23]) {
                            let idx = cpu.x[21] as usize;
                            if j.cached.is_none()
                                && j.mode_ready
                                && cpu.fp_control_register() == j.shape.fp
                                && idx < j.shape.blocks()
                                && (self.profile == Profile::Crossy
                                    || j.input_proof[idx / 64] & (1u64 << (idx % 64)) != 0)
                                && cpu.x[0] == j.image
                                && cpu.x[3] == (idx % j.shape.nx() * j.shape.b) as u64
                                && cpu.x[4] == (idx / j.shape.nx() * j.shape.b) as u64
                                && cpu.x[5] == 0
                                && cpu.x[6].checked_add(8).is_some()
                                && mem.read_u64(cpu.x[6]).ok() == Some(1u64 << 32)
                                && mem.read_u64(cpu.x[6] + 8).ok() == Some((3u64 << 32) | 2)
                            {
                                j.mark_stored(idx);
                                if self.profile == Profile::Crossy
                                    && !self.record_only
                                    && self.samples.len() < 1024
                                    && self.constants.len() < MAX_CONSTANTS
                                {
                                    if let Some(key) = ConstantKey::from(j.shape, &j.input, idx) {
                                        if !self.constants.contains_key(&key) {
                                            self.samples.insert(
                                                cpu.sp,
                                                Sample {
                                                    ctx: cpu.x[23],
                                                    idx,
                                                    key,
                                                },
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                    return false;
                };
                if e.ctx != cpu.x[23] || e.idx != cpu.x[21] as usize {
                    return false;
                }
                if site == SYMBOLIC && e.stage == 1 {
                    e.stage = 2;
                    return true;
                }
                if site == STORE && e.stage == 2 {
                    if let Some(j) = self.jobs.get_mut(&e.ctx) {
                        j.hit_blocks += 1;
                        if e.solid {
                            j.constants += 1;
                            j.mark_stored(e.idx);
                        }
                    }
                    self.stages.remove(&cpu.sp);
                    return true;
                }
                false
            }
            CHUNK_DONE => {
                self.finish_sample(cpu, mem);
                false
            }
            _ => false,
        }
    }
}

pub fn install(machine: &mut Machine, cache_root: &Path) {
    let mem = &machine.memory;
    let profile = match mem.read_bytes(BASE + 0x1488, 16).ok().as_deref() {
        Some(x) if x == UUID => Profile::Crossy,
        Some(x) if x == SUBWAY_UUID => Profile::Subway,
        _ => return,
    };
    let mode = std::env::var(match profile {
        Profile::Crossy => "WINEGLASS_ASTC_CACHE",
        Profile::Subway => "WINEGLASS_SUBWAY_ASTC_CACHE",
    })
    .unwrap_or_default();
    if !matches!(mode.as_str(), "record" | "1")
        || env!("WINEGLASS_ASTC_CACHE_EPOCH") == "unavailable"
        || machine.trace
        || std::env::var_os("WINEGLASS_GUEST_CALLBACK_PROFILE").is_some()
        || machine.native_calls.is_some()
    {
        return;
    }
    // Verify caller ABI, worker arguments, identity swizzle, block-control loop,
    // pixel implementation and pool configuration, not just an address or title.
    let spans: &[(u64, usize, u32)] = match profile {
        Profile::Crossy => &[
            (0xfd7b34, 0x274, 0x0c3206e4),
            (0xfd9a60, 0xf4, 0xd0ac3519),
            (WORKER, 0x40, 0x6b67eaa5),
            (0x1a46c98, 0x294, 0x15c30627),
            (0x5bc9350, 16, 0x278eafa9),
            (0x1a44b44, 0x60, 0x8ca39868),
            (0x1a47734, 0x60, 0xdec01680),
        ],
        Profile::Subway => &[
            (0x1d3ab58, 0xf80, 0x1bc43247),
            (0x1d3c7ec, 0x11c, 0x7182183e),
            (0x1d3c908, 0xbc, 0x88eb8b8e),
            (0x1d3d030, 0x40, 0xafb4e7fc),
            (0x252d76c, 0x298, 0x0c10b4a8),
            (0x61263b0, 16, 0x278eafa9),
            (0x252aa88, 0xf50, 0x953121d4),
            (0x252e19c, 0x584, 0x06ebc8d8),
            (0x252da58, 0x678, 0x3501d10d),
            (0x252e0d0, 0x6c, 0x4fdd369f),
            (0x252da04, 0x18, 0x33af63cd),
        ],
    };
    for &(off, n, crc) in spans {
        if !mem
            .read_bytes(BASE + off, n)
            .is_ok_and(|b| crc32fast::hash(&b) == crc)
        {
            return;
        }
    }
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        if !matches!(cache_root.components().next(),Some(Component::Prefix(p)) if matches!(p.kind(),Prefix::Disk(_)|Prefix::VerbatimDisk(_)))
        {
            return;
        }
    }
    let dir = cache_root.join(match profile {
        Profile::Crossy => "astc-guest-v1-5f892179",
        Profile::Subway => "astc-guest-v1-e8e6bc80",
    });
    if fs::create_dir_all(&dir).is_err() || !plain_dir(&dir) {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).is_err() {
            return;
        }
    }
    let mut memo = Memo {
        profile,
        dir,
        record_only: mode == "record",
        native_mode: profile == Profile::Crossy
            && mode == "1"
            && std::env::var_os("WINEGLASS_ASTC_NATIVE").as_deref()
                == Some(std::ffi::OsStr::new("1")),
        jobs: HashMap::new(),
        stages: HashMap::new(),
        samples: HashMap::new(),
        constants: HashMap::new(),
        logs: 0,
    };
    eprintln!(
        "[astc-cache] exact guest texture cache enabled (mode {mode}, cold constants {}, epoch {})",
        profile == Profile::Crossy && !memo.record_only,
        env!("WINEGLASS_ASTC_CACHE_EPOCH")
    );
    machine.native_calls = Some((
        profile.sites().into_iter().map(|x| BASE + x).collect(),
        Box::new(move |pc, cpu, mem| memo.on_call(pc, cpu, mem)),
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    const CTX: u64 = 0x1000;
    const ARGS: u64 = 0x1800;
    const IMAGE: u64 = 0x1a00;
    const PLANES: u64 = 0x1c00;
    const SRC: u64 = 0x2200;
    const DST: u64 = 0x3008;
    const SP: u64 = 0x4000;
    fn fixture(b: u32) -> (GuestMemory, CpuState, Shape, Vec<u8>, Vec<u8>) {
        let s = Shape::new(7, 9, b).unwrap();
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 0x5000);
        let mut cpu = CpuState::new(0, SP);
        for (off, value) in [(0, 1), (8, b), (12, b), (16, 1), (0x68, 2)] {
            m.write_u32(CTX + off, value).unwrap()
        }
        for (off, value) in [(0, CTX), (8, SRC), (16, s.inputs() as u64), (24, IMAGE)] {
            m.write_u64(ARGS + off, value).unwrap()
        }
        for (off, value) in [(0, 7), (4, 9), (8, 1), (12, 0)] {
            m.write_u32(IMAGE + off, value).unwrap()
        }
        m.write_u64(IMAGE + 16, PLANES).unwrap();
        m.write_u64(PLANES, DST).unwrap();
        m.write_u64(SP + 0x40, IMAGE).unwrap();
        let src: Vec<u8> = (0..s.inputs()).map(|x| (x * 31) as u8).collect();
        let px: Vec<u8> = (0..s.outputs()).map(|x| (x * 17 + x / 4) as u8).collect();
        m.write_bytes(SRC, &src).unwrap();
        m.write_bytes(DST, &px).unwrap();
        cpu.x[1] = BASE + WORKER;
        cpu.x[2] = ARGS;
        cpu.x[3] = 2;
        cpu.x[21] = if b == 4 { 130 } else { 134 };
        cpu.x[23] = 8;
        cpu.x[26] = 8;
        (m, cpu, s, src, px)
    }
    fn directory(name: &str) -> PathBuf {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let p = std::env::temp_dir().join(format!(
            "wineglass-astc-memo-test-{name}-{}-{n}",
            std::process::id()
        ));
        fs::create_dir(&p).unwrap();
        p
    }
    fn memo(dir: &Path) -> Memo {
        Memo {
            profile: Profile::Crossy,
            dir: dir.to_owned(),
            record_only: false,
            native_mode: false,
            jobs: HashMap::new(),
            stages: HashMap::new(),
            samples: HashMap::new(),
            constants: HashMap::new(),
            logs: 0,
        }
    }
    fn cleanup(dir: &Path) {
        for e in fs::read_dir(dir).unwrap() {
            fs::remove_file(e.unwrap().path()).unwrap()
        }
        fs::remove_dir(dir).unwrap()
    }

    #[test]
    fn subway_record_replay_requires_real_stack_copy_and_exact_completion() {
        let dir = directory("subway");
        let (mut m, mut cpu, s, src, rgba) = fixture(4);
        let mut memo = memo(&dir);
        memo.profile = Profile::Subway;
        memo.record_only = true;
        m.write_u32(CTX + 0x5c, 2).unwrap();
        cpu.x[1] = BASE + Profile::Subway.worker();
        // Destination overlapping the context or header cannot create a job.
        m.write_u64(PLANES, CTX).unwrap();
        assert!(!memo.on_call(BASE + SUBWAY_SITES[0], &mut cpu, &mut m));
        assert!(memo.jobs.is_empty());
        m.write_u64(PLANES, DST).unwrap();
        assert!(!memo.on_call(BASE + SUBWAY_SITES[0], &mut cpu, &mut m));
        assert!(memo.jobs.contains_key(&CTX));
        let original = cpu.x;
        m.write_u64(0x1e00, 1u64 << 32).unwrap();
        m.write_u64(0x1e08, (3u64 << 32) | 2).unwrap();
        let physical = |m: &mut GuestMemory, cpu: &mut CpuState, i: usize| {
            cpu.x[23] = CTX;
            cpu.x[24] = SRC;
            cpu.x[21] = i as u64;
            cpu.x[20] = (16 * i) as u64;
            cpu.x[1] = SP + 0xc0;
            cpu.x[25] = (i % s.nx()) as u64;
            cpu.x[26] = (i / s.nx()) as u64;
            cpu.x[27] = 0;
            cpu.x[28] = 0x1e00;
            m.write_bytes(SP + 0xc0, &src[i * 16..i * 16 + 16]).unwrap();
        };
        for i in 0..s.blocks() {
            physical(&mut m, &mut cpu, i);
            assert!(!memo.on_call(BASE + SUBWAY_SITES[2], &mut cpu, &mut m));
            cpu.x[0] = IMAGE;
            cpu.x[3] = (i % s.nx() * s.b) as u64;
            cpu.x[4] = (i / s.nx() * s.b) as u64;
            cpu.x[5] = 0;
            cpu.x[6] = 0x1e00;
            assert!(!memo.on_call(BASE + SUBWAY_SITES[4], &mut cpu, &mut m));
        }
        cpu.x[2] = CTX;
        // The Crossy completion aliases alone cannot publish this profile.
        m.write_u32(CTX + 0x104, s.blocks() as u32).unwrap();
        m.write_u32(CTX + 0x108, s.blocks() as u32).unwrap();
        assert!(!memo.on_call(BASE + SUBWAY_SITES[1], &mut cpu, &mut m));
        assert!(cached(&dir, s, &src, crc32fast::hash(&src)).is_none());
        // A complete real record path now publishes only after all distinct stores
        // and the correct guest counters are observed.
        cpu.x = original;
        assert!(!memo.on_call(BASE + SUBWAY_SITES[0], &mut cpu, &mut m));
        for i in 0..s.blocks() {
            physical(&mut m, &mut cpu, i);
            assert!(!memo.on_call(BASE + SUBWAY_SITES[2], &mut cpu, &mut m));
            cpu.x[0] = IMAGE;
            cpu.x[3] = (i % s.nx() * s.b) as u64;
            cpu.x[4] = (i / s.nx() * s.b) as u64;
            cpu.x[5] = 0;
            cpu.x[6] = 0x1e00;
            assert!(!memo.on_call(BASE + SUBWAY_SITES[4], &mut cpu, &mut m));
        }
        cpu.x[2] = CTX;
        m.write_u32(CTX + 0xf4, s.blocks() as u32).unwrap();
        m.write_u32(CTX + 0xf8, s.blocks() as u32).unwrap();
        assert!(!memo.on_call(BASE + SUBWAY_SITES[1], &mut cpu, &mut m));
        assert_eq!(
            cached(&dir, s, &src, crc32fast::hash(&src)),
            Some(rgba.clone())
        );
        m.write_u32(CTX + 0xf4, 0).unwrap();
        m.write_u32(CTX + 0xf8, 0).unwrap();
        memo.record_only = false;
        cpu.x = original;
        assert!(!memo.on_call(BASE + SUBWAY_SITES[0], &mut cpu, &mut m));
        physical(&mut m, &mut cpu, 0);
        m.write_bytes(SP + 0xc0, &[src[0] ^ 1]).unwrap();
        assert!(!memo.on_call(BASE + SUBWAY_SITES[2], &mut cpu, &mut m));
        assert!(memo.stages.is_empty());
        physical(&mut m, &mut cpu, 0);
        m.write_bytes(SRC, &[src[0] ^ 1]).unwrap();
        assert!(!memo.on_call(BASE + SUBWAY_SITES[2], &mut cpu, &mut m));
        m.write_bytes(SRC, &[src[0]]).unwrap();
        m.write_bytes(DST, &vec![0; s.outputs()]).unwrap();
        for i in 0..s.blocks() {
            physical(&mut m, &mut cpu, i);
            for k in [2, 3, 4] {
                assert!(memo.on_call(BASE + SUBWAY_SITES[k], &mut cpu, &mut m));
            }
        }
        assert_eq!(m.read_bytes(DST, s.outputs()).unwrap(), rgba);
        assert_eq!(m.read_u32(CTX + 0xf4).unwrap(), 0);
        assert_eq!(m.read_u32(CTX + 0xf8).unwrap(), 0);
        cleanup(&dir);
    }

    #[test]
    fn native_decoder_matches_canonical_ldr_blocks_and_rejects_unverified_modes() {
        for b in [4, 6] {
            let s = Shape::new(7, 9, b).unwrap();
            let block = [
                0xfc, 0xfd, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 17, 17, 202, 202, 99, 99, 51, 51,
            ];
            let mut input = block.repeat(s.blocks());
            assert_eq!(
                native_rgba(s, &input),
                Some([17, 202, 99, 51].repeat(s.w * s.h))
            );
            let mut mode = s;
            mode.fp = 1 << 24;
            assert!(native_rgba(mode, &input).is_none());
            assert!(native_rgba(s, &input[..input.len() - 1]).is_none());
            input[9] = 18;
            assert!(native_rgba(s, &input).is_none());
            input[9] = 17;
            input[1] |= 2;
            assert!(native_rgba(s, &input).is_none());
        }
    }

    #[test]
    fn native_replay_uses_existing_abi_guards_without_publishing_native_cache() {
        let dir = directory("native");
        let (mut m, mut cpu, s, _, _) = fixture(4);
        let mut memo = memo(&dir);
        memo.native_mode = true;
        let block = [
            0xfc, 0xfd, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 17, 17, 202, 202, 99, 99, 51, 51,
        ];
        let src = block.repeat(s.blocks());
        m.write_bytes(SRC, &src).unwrap();
        m.write_bytes(DST - 1, &vec![0xff; s.outputs() + 2])
            .unwrap();
        assert!(!memo.on_call(BASE + START, &mut cpu, &mut m));
        for i in 0..s.blocks() {
            cpu.x[23] = CTX;
            cpu.x[24] = SRC;
            cpu.x[1] = SRC + (i * 16) as u64;
            cpu.x[21] = i as u64;
            cpu.x[25] = (i % s.nx()) as u64;
            cpu.x[26] = (i / s.nx()) as u64;
            cpu.x[27] = 0;
            for site in [PHYSICAL, SYMBOLIC, STORE] {
                assert!(memo.on_call(BASE + site, &mut cpu, &mut m));
            }
        }
        assert!(memo.jobs[&CTX].native);
        assert_eq!(
            m.read_bytes(DST, s.outputs()).unwrap(),
            [17, 202, 99, 51].repeat(s.w * s.h)
        );
        assert_eq!(m.read_u8(DST - 1).unwrap(), 255);
        assert_eq!(m.read_u8(DST + s.outputs() as u64).unwrap(), 255);
        assert_eq!(m.read_u32(CTX + 0x104).unwrap(), 0);
        assert_eq!(m.read_u32(CTX + 0x108).unwrap(), 0);
        m.write_u32(CTX + 0x104, s.blocks() as u32).unwrap();
        m.write_u32(CTX + 0x108, s.blocks() as u32).unwrap();
        cpu.x[2] = CTX;
        assert!(!memo.on_call(BASE + FINISH, &mut cpu, &mut m));
        assert!(cached(&dir, s, &src, crc32fast::hash(&src)).is_none());
        cleanup(&dir);
    }
    #[test]
    fn exact_record_replay_clips_edges_and_preserves_scheduler_state() {
        for b in [4, 6] {
            let dir = directory("edges");
            let (mut m, mut cpu, s, src, px) = fixture(b);
            let mut memo = memo(&dir);
            assert!(!memo.on_call(BASE + START, &mut cpu, &mut m));
            assert!(memo.jobs.contains_key(&CTX));
            let original = cpu.x;
            m.write_u64(0x1e00, 1u64 << 32).unwrap();
            m.write_u64(0x1e08, (3u64 << 32) | 2).unwrap();
            for i in 0..s.blocks() {
                cpu.x[21] = i as u64;
                cpu.x[23] = CTX;
                assert!(!memo.on_call(BASE + PHYSICAL, &mut cpu, &mut m));
                cpu.x[0] = IMAGE;
                cpu.x[3] = (i % s.nx() * s.b) as u64;
                cpu.x[4] = (i / s.nx() * s.b) as u64;
                cpu.x[5] = 0;
                cpu.x[6] = 0x1e00;
                assert!(!memo.on_call(BASE + STORE, &mut cpu, &mut m));
            }
            cpu.x[2] = CTX;
            m.write_u32(CTX + 0x104, s.blocks() as u32).unwrap();
            m.write_u32(CTX + 0x108, s.blocks() as u32).unwrap();
            assert!(!memo.on_call(BASE + FINISH, &mut cpu, &mut m));
            assert_eq!(
                cached(&dir, s, &src, crc32fast::hash(&src)),
                Some(px.clone())
            );
            m.write_bytes(DST - 1, &vec![0xff; s.outputs() + 2])
                .unwrap();
            cpu.x = original;
            assert!(!memo.on_call(BASE + START, &mut cpu, &mut m));
            for i in 0..s.blocks() {
                cpu.x[23] = CTX;
                cpu.x[24] = SRC;
                cpu.x[1] = SRC + (i * 16) as u64;
                cpu.x[21] = i as u64;
                cpu.x[25] = (i % s.nx()) as u64;
                cpu.x[26] = (i / s.nx()) as u64;
                cpu.x[27] = 0;
                for site in [PHYSICAL, SYMBOLIC, STORE] {
                    assert!(memo.on_call(BASE + site, &mut cpu, &mut m))
                }
            }
            assert_eq!(m.read_bytes(DST, s.outputs()).unwrap(), px);
            assert_eq!(m.read_u8(DST - 1).unwrap(), 255);
            assert_eq!(m.read_u8(DST + s.outputs() as u64).unwrap(), 255);
            assert_eq!(m.read_u32(CTX + 0x104).unwrap(), s.blocks() as u32);
            assert_eq!(m.read_u32(CTX + 0x108).unwrap(), s.blocks() as u32);
            cleanup(&dir);
        }
    }
    #[test]
    fn cold_constants_learn_after_real_store_and_reject_other_encodings() {
        let dir = directory("cold");
        let (mut m, mut cpu, s, mut src, _) = fixture(4);
        let mut memo = memo(&dir);
        let color = [17, 202, 99, 51];
        let block = [
            0xfc, 0xfd, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 1, 2, 3, 4, 5, 6, 7, 8,
        ];
        src[..16].copy_from_slice(&block);
        src[16..32].copy_from_slice(&block);
        m.write_bytes(SRC, &src).unwrap();
        m.write_bytes(DST, &vec![0; s.outputs()]).unwrap();
        m.write_u64(0x1e00, 1u64 << 32).unwrap();
        m.write_u64(0x1e08, (3u64 << 32) | 2).unwrap();
        assert!(!memo.on_call(BASE + START, &mut cpu, &mut m));
        cpu.x[23] = CTX;
        cpu.x[21] = 0;
        cpu.x[24] = SRC;
        cpu.x[1] = SRC;
        cpu.x[25] = 0;
        cpu.x[26] = 0;
        cpu.x[27] = 0;
        assert!(!memo.on_call(BASE + PHYSICAL, &mut cpu, &mut m));
        cpu.x[0] = IMAGE;
        cpu.x[3] = 0;
        cpu.x[4] = 0;
        cpu.x[5] = 0;
        cpu.x[6] = 0x1e00;
        assert!(!memo.on_call(BASE + STORE, &mut cpu, &mut m));
        assert!(memo.constants.is_empty()); // pre-store memory is not a sample
        for y in 0..4 {
            m.write_bytes(DST + (y * s.w * 4) as u64, &color.repeat(4))
                .unwrap();
        }
        cpu.x[21] = 1;
        cpu.x[1] = SRC + 16;
        cpu.x[25] = 1;
        assert!(memo.on_call(BASE + PHYSICAL, &mut cpu, &mut m)); // right edge is only 3 pixels
        assert!(memo.on_call(BASE + SYMBOLIC, &mut cpu, &mut m));
        assert!(memo.on_call(BASE + STORE, &mut cpu, &mut m));
        assert_eq!(memo.constants.len(), 1);
        for y in 0..4 {
            assert_eq!(
                m.read_bytes(DST + (y * s.w * 4) as u64, 7 * 4).unwrap(),
                color.repeat(7)
            );
        }
        assert_eq!(
            m.read_bytes(DST + (4 * s.w * 4) as u64, 7 * 4).unwrap(),
            vec![0; 7 * 4]
        );
        let mut other = block;
        other[8] ^= 0x40;
        assert_ne!(ConstantKey::from(s, &other, 0).unwrap().bytes, block);
        other = block;
        other[1] |= 2;
        assert!(ConstantKey::from(s, &other, 0).is_none());
        let mut other_shape = s;
        other_shape.fp = 1 << 24;
        assert!(!memo
            .constants
            .contains_key(&ConstantKey::from(other_shape, &block, 0).unwrap()));
        cleanup(&dir);
    }

    #[test]
    fn partial_faulted_or_changed_work_and_invalid_formats_never_hit() {
        let dir = directory("reject");
        let (mut m, mut cpu, s, src, px) = fixture(6);
        let crc = crc32fast::hash(&src);
        let mut memo = memo(&dir);
        assert!(Shape::new(2049, 10, 6).is_none());
        let original = cpu.x;
        cpu.x[21] = 145;
        assert!(!memo.on_call(BASE + START, &mut cpu, &mut m));
        assert!(memo.jobs.is_empty());
        cpu.x = original;
        assert!(!memo.on_call(BASE + START, &mut cpu, &mut m));
        cpu.x[2] = CTX;
        m.write_u32(CTX + 0x108, s.blocks() as u32).unwrap();
        assert!(!memo.on_call(BASE + FINISH, &mut cpu, &mut m));
        assert!(cached(&dir, s, &src, crc).is_none());
        assert!(publish(&dir, s, &src, &px, crc));
        let mut changed = src.clone();
        changed[0] ^= 1;
        assert!(cached(&dir, s, &changed, crc).is_none()); // even a colliding lookup is rejected
        cpu.x = original;
        assert!(!memo.on_call(BASE + START, &mut cpu, &mut m));
        m.write_bytes(SRC, &changed).unwrap();
        cpu.x[1] = SRC;
        cpu.x[21] = 0;
        cpu.x[23] = CTX;
        cpu.x[24] = SRC;
        cpu.x[25] = 0;
        cpu.x[26] = 0;
        cpu.x[27] = 0;
        assert!(!memo.on_call(BASE + PHYSICAL, &mut cpu, &mut m));
        assert!(!memo.on_call(BASE + SYMBOLIC, &mut cpu, &mut m));
        assert!(!memo.on_call(BASE + STORE, &mut cpu, &mut m));
        let path = s.path(&dir, crc);
        let mut record = fs::read(&path).unwrap();
        *record.last_mut().unwrap() ^= 1;
        fs::write(&path, record).unwrap();
        assert!(cached(&dir, s, &src, crc).is_none());
        cleanup(&dir);
    }
}
