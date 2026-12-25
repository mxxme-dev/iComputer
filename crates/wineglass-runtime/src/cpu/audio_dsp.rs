//! Exact, scheduler-bounded fusion for an interleaved stereo gain/add loop.
use super::{CpuState, GuestMemory};

const WORDS: usize = 40;
pub(super) const BYTES: usize = WORDS * 4;
pub(super) const FIRST_WORD: u32 = ldr_s(1, 19, 0);

// Match instruction fields rather than a guest executable address.
const fn ldr_s(rt: u32, rn: u32, offset: u32) -> u32 {
    0xbd40_0000 | ((offset / 4) << 10) | (rn << 5) | rt
}
const fn str_s(rt: u32, rn: u32, offset: u32) -> u32 {
    0xbd00_0000 | ((offset / 4) << 10) | (rn << 5) | rt
}
const fn ldp_s(rt: u32, rt2: u32, rn: u32, offset: u32) -> u32 {
    0x2d40_0000 | ((offset / 4) << 15) | (rt2 << 10) | (rn << 5) | rt
}
const fn fmul_s(rd: u32, rn: u32, rm: u32) -> u32 {
    0x1e20_0800 | (rm << 16) | (rn << 5) | rd
}
const fn fadd_s(rd: u32, rn: u32, rm: u32) -> u32 {
    0x1e20_2800 | (rm << 16) | (rn << 5) | rd
}

pub(super) const fn stereo_words() -> [u32; WORDS] {
    let mut words = [0; WORDS];
    let mut p = 0;
    while p < 4 {
        let o = (p * 8) as u32;
        let i = p * 9;
        words[i] = ldr_s(1, 19, o);
        words[i + 1] = fmul_s(1, 0, 1);
        words[i + 2] = ldp_s(3, 4, 20, o);
        words[i + 3] = fadd_s(1, 3, 1);
        words[i + 4] = str_s(1, 20, o);
        words[i + 5] = ldr_s(1, 19, o + 4);
        words[i + 6] = fmul_s(1, 2, 1);
        words[i + 7] = fadd_s(1, 4, 1);
        words[i + 8] = str_s(1, 20, o + 4);
        p += 1;
    }
    words[36] = 0x9100_8273; // ADD X19,X19,#32
    words[37] = 0x9100_8294; // ADD X20,X20,#32
    words[38] = 0x7100_0508; // SUBS W8,W8,#1
    words[39] = 0x5400_0001 | ((((-39i32) as u32) & 0x7ffff) << 5);
    words
}

const fn stereo_bytes() -> [u8; BYTES] {
    let words = stereo_words();
    let mut bytes = [0; BYTES];
    let mut i = 0;
    while i < WORDS {
        let w = words[i].to_le_bytes();
        let mut j = 0;
        while j < 4 {
            bytes[i * 4 + j] = w[j];
            j += 1;
        }
        i += 1;
    }
    bytes
}
const EXPECTED: [u8; BYTES] = stereo_bytes();

/// Complete only whole loop iterations and retire their exact instruction
/// count. Failed next iterations remain untouched for scalar fault handling.
pub(super) fn try_stereo_loop(cpu: &mut CpuState, memory: &mut GuestMemory, max_count: u32) -> u32 {
    if max_count < WORDS as u32 || cpu.fp_control_register() != 0 {
        return 0;
    }
    let pc = cpu.pc;
    let Some(end_pc) = pc.checked_add(BYTES as u64) else {
        return 0;
    };
    if memory.page_slice(pc, BYTES) != Some(EXPECTED.as_slice()) {
        return 0;
    }
    let w8 = cpu.x[8] as u32;
    if w8 == 0 {
        return 0;
    }
    let n = (max_count / WORDS as u32).min(w8);
    let g = [
        f32::from_bits(cpu.fp[0] as u32),
        f32::from_bits(cpu.fp[2] as u32),
    ];
    // Preserve NaN payload and exceptional behavior by deferring to scalar.
    if !g.iter().all(|v| v.is_finite()) {
        return 0;
    }
    let mut iterations = 0;
    for _ in 0..n {
        let (src, dst) = (cpu.x[19], cpu.x[20]);
        let (Some(src_end), Some(dst_end)) = (src.checked_add(32), dst.checked_add(32)) else {
            break;
        };
        // Scalar reads/stores interleave; omit any overlapping operands and
        // writes into future loop instructions (self-modifying code).
        if src < dst_end && dst < src_end || dst < end_pc && pc < dst_end {
            break;
        }
        let (Ok(input), Ok(old)) = (memory.read_array::<32>(src), memory.read_array::<32>(dst))
        else {
            break;
        };
        let mut output = [0; 32];
        let mut valid = true;
        for i in 0..8 {
            let at = i * 4;
            let source = f32::from_le_bytes(input[at..at + 4].try_into().unwrap());
            let prior = f32::from_le_bytes(old[at..at + 4].try_into().unwrap());
            if !source.is_finite() || !prior.is_finite() {
                valid = false;
                break;
            }
            // Same f64 intermediate and f32 rounding at each operation as
            // execute_fp. Never fuse the multiply and add into an FMA.
            let product = (f64::from(g[i & 1]) * f64::from(source)) as f32;
            let out = (f64::from(prior) + f64::from(product)) as f32;
            if !product.is_finite() || !out.is_finite() {
                valid = false;
                break;
            }
            output[at..at + 4].copy_from_slice(&out.to_le_bytes());
        }
        if !valid {
            break;
        }
        // Both whole spans were preflighted. Retain the normal write path
        // for its instruction-cache and exclusive-monitor invalidation.
        if memory.write_bytes(dst, &output).is_err() {
            break;
        }
        cpu.x[19] = src_end;
        cpu.x[20] = dst_end;
        // Match current scalar register semantics; these scalar LDR, LDP
        // and arithmetic instructions leave fp_hi unchanged.
        cpu.fp[3] = u32::from_le_bytes(old[24..28].try_into().unwrap()) as u64;
        cpu.fp[4] = u32::from_le_bytes(old[28..32].try_into().unwrap()) as u64;
        cpu.fp[1] = u32::from_le_bytes(output[28..32].try_into().unwrap()) as u64;
        let before = cpu.x[8] as u32;
        let after = before.wrapping_sub(1);
        cpu.x[8] = u64::from(after);
        cpu.set_flags_sub(u64::from(before), 1, u64::from(after), 32);
        cpu.pc = if after == 0 { end_pc } else { pc };
        iterations += 1;
    }
    iterations * WORDS as u32
}

// Four interleaved stereo pairs with a full 2x2 gain matrix, including
// the intermediate stores and separate scalar rounding of every FMUL/FADD.
const MATRIX_WORDS: usize = 72;
const MATRIX_BYTES: usize = MATRIX_WORDS * 4;
pub(super) const MATRIX_FIRST_WORD: u32 = ldr_s(4, 19, 0);
const fn matrix_words() -> [u32; MATRIX_WORDS] {
    let mut w = [0; MATRIX_WORDS];
    let mut p = 0;
    while p < 4 {
        let o = (p * 8) as u32;
        let i = p * 17;
        w[i] = ldr_s(4, 19, o);
        w[i + 1] = fmul_s(4, 0, 4);
        w[i + 2] = ldp_s(5, 6, 20, o);
        w[i + 3] = fadd_s(4, 5, 4);
        w[i + 4] = str_s(4, 20, o);
        w[i + 5] = ldr_s(5, 19, o + 4);
        w[i + 6] = fmul_s(5, 3, 5);
        w[i + 7] = fadd_s(4, 4, 5);
        w[i + 8] = str_s(4, 20, o);
        w[i + 9] = ldr_s(4, 19, o);
        w[i + 10] = fmul_s(4, 1, 4);
        w[i + 11] = fadd_s(4, 6, 4);
        w[i + 12] = str_s(4, 20, o + 4);
        w[i + 13] = ldr_s(5, 19, o + 4);
        w[i + 14] = fmul_s(5, 2, 5);
        w[i + 15] = fadd_s(4, 4, 5);
        w[i + 16] = str_s(4, 20, o + 4);
        p += 1;
    }
    w[68] = 0x9100_8273;
    w[69] = 0x9100_8294;
    w[70] = 0x7100_0508;
    w[71] = bne_back(71);
    w
}
const MATRIX_EXPECTED: [u8; MATRIX_BYTES] = words_bytes(matrix_words());

fn try_matrix_loop(cpu: &mut CpuState, memory: &mut GuestMemory, max_count: u32) -> u32 {
    if max_count < MATRIX_WORDS as u32 || cpu.fp_control_register() != 0 {
        return 0;
    }
    let pc = cpu.pc;
    let Some(end_pc) = pc.checked_add(MATRIX_BYTES as u64) else {
        return 0;
    };
    if memory.page_slice(pc, MATRIX_BYTES) != Some(MATRIX_EXPECTED.as_slice()) {
        return 0;
    }
    let count = cpu.x[8] as u32;
    if count == 0 {
        return 0;
    }
    let g = [0, 1, 2, 3].map(|i| f32::from_bits(cpu.fp[i] as u32));
    if !g.iter().all(|v| v.is_finite()) {
        return 0;
    }
    let mut iterations = 0;
    for _ in 0..(max_count / MATRIX_WORDS as u32).min(count) {
        let (src, dst) = (cpu.x[19], cpu.x[20]);
        let (Some(src_end), Some(dst_end)) = (src.checked_add(32), dst.checked_add(32)) else {
            break;
        };
        // Inputs are reread after intermediate output stores in the original.
        // Reject overlap and writes into the candidate code rather than batch
        // operations with a different memory ordering.
        if src < dst_end && dst < src_end || dst < end_pc && pc < dst_end {
            break;
        }
        let (Ok(input), Ok(old)) = (memory.read_array::<32>(src), memory.read_array::<32>(dst))
        else {
            break;
        };
        let mut output = [0; 32];
        let mut s5 = 0.0f32;
        let mut s6 = 0.0f32;
        let mut valid = true;
        for i in 0..4 {
            let at = i * 8;
            let word = |bytes: &[u8; 32], j: usize| {
                f32::from_le_bytes(bytes[j..j + 4].try_into().unwrap())
            };
            let (left, right) = (word(&input, at), word(&input, at + 4));
            let (old_l, old_r) = (word(&old, at), word(&old, at + 4));
            if ![left, right, old_l, old_r].iter().all(|v| v.is_finite()) {
                valid = false;
                break;
            }
            // Mirror scalar execute_fp's f64 intermediate and f32 rounding
            // after every operation. No fused multiply/add or reassociation.
            let mul = |a: f32, b: f32| (f64::from(a) * f64::from(b)) as f32;
            let add = |a: f32, b: f32| (f64::from(a) + f64::from(b)) as f32;
            let p0 = mul(g[0], left);
            let p3 = mul(g[3], right);
            let t0 = add(old_l, p0);
            let out_l = add(t0, p3);
            let p1 = mul(g[1], left);
            let p2 = mul(g[2], right);
            let t1 = add(old_r, p1);
            let out_r = add(t1, p2);
            if ![p0, p3, t0, out_l, p1, p2, t1, out_r]
                .iter()
                .all(|v| v.is_finite())
            {
                valid = false;
                break;
            }
            output[at..at + 4].copy_from_slice(&out_l.to_le_bytes());
            output[at + 4..at + 8].copy_from_slice(&out_r.to_le_bytes());
            s5 = p2;
            s6 = old_r;
        }
        if !valid {
            break;
        }
        // All reads and arithmetic preflighted; normal write path preserves
        // exclusive monitor and code-cache invalidation. In a whole admitted
        // iteration no guest observer or scheduling boundary can intervene.
        if memory.write_bytes(dst, &output).is_err() {
            break;
        }
        cpu.x[19] = src_end;
        cpu.x[20] = dst_end;
        cpu.fp[4] = u32::from_le_bytes(output[28..32].try_into().unwrap()) as u64;
        cpu.fp[5] = s5.to_bits() as u64;
        cpu.fp[6] = s6.to_bits() as u64;
        let before = cpu.x[8] as u32;
        let after = before.wrapping_sub(1);
        cpu.x[8] = u64::from(after);
        cpu.set_flags_sub(u64::from(before), 1, u64::from(after), 32);
        cpu.pc = if after == 0 { end_pc } else { pc };
        iterations += 1;
    }
    iterations * MATRIX_WORDS as u32
}

const PCM_WORDS: usize = 36;
const PCM_BYTES: usize = PCM_WORDS * 4;
const TAIL_WORDS: usize = 12;
const TAIL_BYTES: usize = TAIL_WORDS * 4;
pub(super) const PCM_FIRST_WORD: u32 = ldr_s(1, 1, 0);

// Generated from AArch64 instruction fields, not tied to an image address.
const fn ldr_s_reg(rt: u32, rn: u32, rm: u32) -> u32 {
    0xbc60_7800 | (rm << 16) | (rn << 5) | rt
}
const fn fcvtzs_w(rd: u32, rn: u32) -> u32 {
    0x1e38_0000 | (rn << 5) | rd
}
const fn cmp_w(rn: u32, rm: u32) -> u32 {
    0x6b00_001f | (rm << 16) | (rn << 5)
}
const fn csel_w(rd: u32, rn: u32, rm: u32, cond: u32) -> u32 {
    0x1a80_0000 | (rm << 16) | (cond << 12) | (rn << 5) | rd
}
const fn cmn_w_32768(rn: u32) -> u32 {
    0x3140_201f | (rn << 5)
}
const fn strh_reg(rt: u32, rn: u32, rm: u32) -> u32 {
    0x7820_7800 | (rm << 16) | (rn << 5) | rt
}
const fn add_x(rd: u32, rn: u32, rm: u32) -> u32 {
    0x8b00_0000 | (rm << 16) | (rn << 5) | rd
}
const fn bne_back(distance: i32) -> u32 {
    0x5400_0001 | ((((-distance) as u32) & 0x7ffff) << 5)
}

pub(super) const fn pcm_words() -> [u32; PCM_WORDS] {
    let dst = [3, 7, 19, 20];
    let mut w = [0; PCM_WORDS];
    let mut i = 0;
    while i < 4 {
        w[3 * i] = if i == 0 {
            PCM_FIRST_WORD
        } else {
            ldr_s_reg(1, 1, (8 + i) as u32)
        };
        w[3 * i + 1] = fmul_s(1, 0, 1);
        w[3 * i + 2] = fcvtzs_w(dst[i], 1);
        let at = 12 + i * 5;
        w[at] = cmp_w(dst[i], 16);
        w[at + 1] = csel_w(3, dst[i], 16, 11); // LT
        w[at + 2] = cmn_w_32768(3);
        w[at + 3] = csel_w(3, 3, 17, 12); // GT
        w[at + 4] = if i == 0 {
            0x7900_0003
        } else {
            strh_reg(3, 0, (11 + i) as u32)
        };
        i += 1;
    }
    w[32] = add_x(0, 0, 15);
    w[33] = add_x(1, 1, 2);
    w[34] = 0x7100_0508; // SUBS W8,W8,#1
    w[35] = bne_back(35);
    w
}

const fn pcm_tail_words() -> [u32; TAIL_WORDS] {
    [
        PCM_FIRST_WORD,
        fmul_s(1, 0, 1),
        fcvtzs_w(13, 1),
        cmp_w(13, 11),
        csel_w(13, 13, 11, 11),
        cmn_w_32768(13),
        csel_w(13, 13, 12, 12),
        0x7900_000d, // STRH W13,[X0]
        add_x(0, 0, 9),
        add_x(1, 1, 10),
        0x7100_0508,
        bne_back(11),
    ]
}

const fn words_bytes<const W: usize, const B: usize>(words: [u32; W]) -> [u8; B] {
    let mut bytes = [0; B];
    let mut i = 0;
    while i < W {
        let w = words[i].to_le_bytes();
        let mut j = 0;
        while j < 4 {
            bytes[i * 4 + j] = w[j];
            j += 1;
        }
        i += 1;
    }
    bytes
}
const PCM_EXPECTED: [u8; PCM_BYTES] = words_bytes(pcm_words());
const TAIL_EXPECTED: [u8; TAIL_BYTES] = words_bytes(pcm_tail_words());

/// Conservative dispatch span, including the longer PCM variant.
pub(super) fn span(first: u32) -> Option<usize> {
    match first {
        FIRST_WORD => Some(BYTES),
        MATRIX_FIRST_WORD => Some(MATRIX_BYTES),
        PCM_FIRST_WORD => Some(PCM_BYTES),
        RMS_FIRST_WORD => Some(RMS_WORDS.len() * 4),
        PEAK_FIRST_WORD => Some(PEAK_WORDS.len() * 4),
        _ => None,
    }
}

pub(super) fn try_loop(
    first: u32,
    cpu: &mut CpuState,
    memory: &mut GuestMemory,
    budget: u32,
) -> u32 {
    match first {
        FIRST_WORD => try_stereo_loop(cpu, memory, budget),
        MATRIX_FIRST_WORD => try_matrix_loop(cpu, memory, budget),
        PCM_FIRST_WORD => try_pcm_loop(cpu, memory, budget),
        RMS_FIRST_WORD => try_envelope_loop(cpu, memory, budget, true),
        PEAK_FIRST_WORD => try_envelope_loop(cpu, memory, budget, false),
        _ => 0,
    }
}

fn indexed(base: u64, index: u64, scale: i64) -> Option<u64> {
    base.checked_add_signed((index as i64).checked_mul(scale)?)
}

/// Float gain, scalar truncation to signed i32, signed clamp then 16-bit store.
/// Handles exactly the four-sample unrolled loop and one-sample tail. Strided
/// loads all happen before stores; arbitrary aliases therefore retain the
/// original store order. All memory and arithmetic checks precede any write.
fn try_pcm_loop(cpu: &mut CpuState, memory: &mut GuestMemory, max_count: u32) -> u32 {
    if cpu.fp_control_register() != 0 {
        return 0;
    }
    let pc = cpu.pc;
    let (tail, words, bytes) = if memory.page_slice(pc, PCM_BYTES) == Some(PCM_EXPECTED.as_slice())
    {
        (false, PCM_WORDS as u32, PCM_BYTES)
    } else if memory.page_slice(pc, TAIL_BYTES) == Some(TAIL_EXPECTED.as_slice()) {
        (true, TAIL_WORDS as u32, TAIL_BYTES)
    } else {
        return 0;
    };
    let Some(end_pc) = pc.checked_add(bytes as u64) else {
        return 0;
    };
    let w8 = cpu.x[8] as u32;
    if w8 == 0 || max_count < words {
        return 0;
    }
    let gain = f32::from_bits(cpu.fp[0] as u32);
    if !gain.is_finite() {
        return 0;
    }
    let upper = cpu.x[if tail { 11 } else { 16 }] as i32;
    let lower = cpu.x[if tail { 12 } else { 17 }] as i32;
    let count = if tail { 1 } else { 4 };
    let mut iterations = 0;
    for _ in 0..(max_count / words).min(w8) {
        let (src, dst) = (cpu.x[1], cpu.x[0]);
        let Some(next_src) = indexed(src, cpu.x[if tail { 10 } else { 2 }], 1) else {
            break;
        };
        let Some(next_dst) = indexed(dst, cpu.x[if tail { 9 } else { 15 }], 1) else {
            break;
        };
        let mut inputs = [0; 4];
        let mut outputs = [0; 4];
        inputs[0] = src;
        outputs[0] = dst;
        let mut ok = true;
        for i in 1..count {
            let (Some(a), Some(b)) = (
                indexed(src, cpu.x[8 + i], 4),
                indexed(dst, cpu.x[11 + i], 2),
            ) else {
                ok = false;
                break;
            };
            inputs[i] = a;
            outputs[i] = b;
        }
        if !ok {
            break;
        }
        for &a in &outputs[..count] {
            let Some(e) = a.checked_add(2) else {
                ok = false;
                break;
            };
            if !memory.is_mapped(a, 2) || a < end_pc && pc < e {
                ok = false;
                break;
            }
        }
        if !ok {
            break;
        }
        // Snapshot all source values, mirroring the original load-before-store
        // ordering even if source and destination aliases are present.
        let mut raw = [0i32; 4];
        let mut values = [0i32; 4];
        let mut last_fp = 0;
        for (i, &a) in inputs[..count].iter().enumerate() {
            let Ok(bits) = memory.read_u32(a) else {
                ok = false;
                break;
            };
            let f = f32::from_bits(bits);
            let product = (f64::from(gain) * f64::from(f)) as f32;
            if !f.is_finite() || !product.is_finite() {
                ok = false;
                break;
            }
            last_fp = product.to_bits();
            raw[i] = f64::from(product).trunc() as i32;
            let v = raw[i].min(upper);
            // CMN x,#32768 + CSEL GT denotes signed x > -32768.
            values[i] = if v > -32768 { v } else { lower };
        }
        if !ok {
            break;
        }
        if !tail
            && outputs[1] == dst.checked_add(2).unwrap_or(u64::MAX)
            && outputs[2] == dst.checked_add(4).unwrap_or(u64::MAX)
            && outputs[3] == dst.checked_add(6).unwrap_or(u64::MAX)
            && memory.is_mapped(dst, 8)
        {
            let mut out = [0; 8];
            for i in 0..4 {
                out[i * 2..i * 2 + 2].copy_from_slice(&(values[i] as u16).to_le_bytes());
            }
            // Preflighted, one normal cache/monitor invalidating write.
            memory
                .write_bytes(dst, &out)
                .expect("preflighted PCM buffer");
        } else {
            for i in 0..count {
                memory
                    .write_bytes(outputs[i], &(values[i] as u16).to_le_bytes())
                    .expect("preflighted PCM sample");
            }
        }
        cpu.fp[1] = u64::from(last_fp);
        if tail {
            cpu.x[13] = values[0] as u32 as u64;
        } else {
            cpu.x[3] = values[3] as u32 as u64;
            cpu.x[7] = raw[1] as u32 as u64;
            cpu.x[19] = raw[2] as u32 as u64;
            cpu.x[20] = raw[3] as u32 as u64;
        }
        cpu.x[0] = next_dst;
        cpu.x[1] = next_src;
        let before = cpu.x[8] as u32;
        let after = before.wrapping_sub(1);
        cpu.x[8] = u64::from(after);
        cpu.set_flags_sub(u64::from(before), 1, u64::from(after), 32);
        cpu.pc = if after == 0 { end_pc } else { pc };
        iterations += 1;
    }
    iterations * words
}

// Exact AArch64 per-channel RMS and peak envelope loops, including hold and
// decay branches. Match every instruction; no dependency on image addresses.
const RMS_WORDS: [u32; 31] = [
    0xbc404584, 0x1e240884, 0x2d7e95c6, 0x1e263884, 0x1e230884, 0x1e202884, 0x1e2428c4, 0xbc1f41c4,
    0x1e252080, 0x540000cd, 0xbc1f81c4, 0xb94022cf, 0xb90001cf, 0x4ea41c85, 0x1400000a, 0xb94001cf,
    0x510005f0, 0xb90001d0, 0x710001ff, 0x540000ac, 0xbd401ac6, 0x1e2608a5, 0x1e2028a5, 0xbc1f81c5,
    0x1e242040, 0x1e24cc42, 0x1e252020, 0x1e25cc21, 0x910061ce, 0xf10005ad, 0x54fffc41,
];
const PEAK_WORDS: [u32; 33] = [
    0xbc404583, 0x1e20c063, 0xbc5f01c4, 0x1e242060, 0x5400008a, 0xbd4016c3, 0x1e230883, 0x1e202863,
    0xbc1f01c3, 0xbc5f41c4, 0x1e242060, 0x540000cd, 0xbc1f41c3, 0xb94022cf, 0xb90001cf, 0x4ea31c64,
    0x1400000a, 0xb94001cf, 0x510005f0, 0xb90001d0, 0x710001ff, 0x540000ac, 0xbd401ac5, 0x1e250884,
    0x1e202884, 0xbc1f41c4, 0x1e232040, 0x1e23cc42, 0x1e242020, 0x1e24cc21, 0x910061ce, 0xf10005ad,
    0x54fffc01,
];
pub(super) const RMS_FIRST_WORD: u32 = RMS_WORDS[0];
pub(super) const PEAK_FIRST_WORD: u32 = PEAK_WORDS[0];
fn envelope_words(rms: bool) -> &'static [u32] {
    if rms {
        &RMS_WORDS
    } else {
        &PEAK_WORDS
    }
}
fn envelope_iteration(
    cpu: &mut CpuState,
    mem: &mut GuestMemory,
    budget: u32,
    rms: bool,
    pc: u64,
    end: u64,
) -> Option<u32> {
    if cpu.x[13] == 0 {
        return None;
    }
    let next_src = cpu.x[12].checked_add(4)?;
    let next_ch = cpu.x[14].checked_add(24)?;
    let state = cpu.x[14].checked_sub(if rms { 12 } else { 16 })?;
    let state_end = cpu.x[14].checked_add(4)?;
    let cfg = cpu.x[22].checked_add(0x14)?;
    let cfg_end = cfg.checked_add(16)?;
    if state < end && pc < state_end || state < cfg_end && cfg < state_end {
        return None;
    }
    let st = mem.read_array::<8>(state).ok()?;
    let config = mem.read_array::<16>(cfg).ok()?;
    let unpack = |b: &[u8], i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
    let sample = f32::from_bits(mem.read_u32(cpu.x[12]).ok()?);
    let old = f32::from_bits(unpack(&st, 0));
    let peak = f32::from_bits(unpack(&st, 4));
    let count = mem.read_u32(cpu.x[14]).ok()?;
    let offset = f32::from_bits(cpu.fp[0] as u32);
    let gain = f32::from_bits(if rms {
        cpu.fp[3] as u32
    } else {
        unpack(&config, 0)
    });
    let decay = f32::from_bits(unpack(&config, 4));
    let (a, b) = (
        f32::from_bits(cpu.fp[2] as u32),
        f32::from_bits(cpu.fp[1] as u32),
    );
    if ![sample, old, peak, offset, gain, decay, a, b]
        .iter()
        .all(|v| v.is_finite())
    {
        return None;
    }
    let mul = |a: f32, b: f32| (f64::from(a) * f64::from(b)) as f32;
    let add = |a: f32, b: f32| (f64::from(a) + f64::from(b)) as f32;
    let sub = |a: f32, b: f32| (f64::from(a) - f64::from(b)) as f32;
    let peak_fall = !rms && sample.abs() < old;
    let value = if rms {
        add(old, add(mul(sub(mul(sample, sample), old), gain), offset))
    } else if peak_fall {
        add(mul(old, gain), offset)
    } else {
        sample.abs()
    };
    let rising = value > peak;
    let falling = !rising && (count as i32) <= 0;
    let held = if rising {
        value
    } else if falling {
        add(mul(peak, decay), offset)
    } else {
        peak
    };
    let n = if rms {
        22
    } else {
        21 + if peak_fall { 3 } else { 0 }
    } + if falling { 4 } else { 0 };
    if n > budget || !value.is_finite() || !held.is_finite() {
        return None;
    }
    let counter = if rising {
        unpack(&config, 12)
    } else {
        count.wrapping_sub(1)
    };
    // All touched words have been preflighted; preserve scalar write order.
    mem.write_u32(state, value.to_bits()).ok()?;
    if rising {
        mem.write_u32(state + 4, held.to_bits()).ok()?;
        mem.write_u32(cpu.x[14], counter).ok()?;
        cpu.x[15] = u64::from(counter);
    } else {
        mem.write_u32(cpu.x[14], counter).ok()?;
        cpu.x[15] = u64::from(count);
        cpu.x[16] = u64::from(counter);
        if falling {
            mem.write_u32(state + 4, held.to_bits()).ok()?;
        }
    }
    let bits = |v: f32| u64::from(v.to_bits());
    if rms {
        cpu.fp[4] = bits(value);
        cpu.fp[5] = bits(held);
        cpu.fp[6] = bits(if falling { decay } else { old });
        if rising {
            cpu.fp_hi[5] = cpu.fp_hi[4];
        }
    } else {
        cpu.fp[3] = bits(value);
        cpu.fp[4] = bits(held);
        if falling {
            cpu.fp[5] = bits(decay);
        }
        if rising {
            cpu.fp_hi[4] = cpu.fp_hi[3];
        }
    }
    if a <= value {
        cpu.fp[2] = bits(value);
    }
    if b <= held {
        cpu.fp[1] = bits(held);
    }
    cpu.x[12] = next_src;
    cpu.x[14] = next_ch;
    let before = cpu.x[13];
    cpu.x[13] = before - 1;
    cpu.set_flags_sub(before, 1, before - 1, 64);
    cpu.pc = if before == 1 { end } else { pc };
    Some(n)
}
fn try_envelope_loop(cpu: &mut CpuState, mem: &mut GuestMemory, budget: u32, rms: bool) -> u32 {
    if budget < 21 || cpu.fp_control_register() != 0 {
        return 0;
    }
    let pc = cpu.pc;
    let words = envelope_words(rms);
    let Some(end) = pc.checked_add((words.len() * 4) as u64) else {
        return 0;
    };
    let Some(code) = mem.page_slice(pc, words.len() * 4) else {
        return 0;
    };
    if !code
        .chunks_exact(4)
        .zip(words)
        .all(|(c, w)| c == w.to_le_bytes())
    {
        return 0;
    }
    let mut done = 0;
    while cpu.pc == pc && budget - done >= 21 {
        let Some(n) = envelope_iteration(cpu, mem, budget - done, rms, pc, end) else {
            break;
        };
        done += n;
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Machine, StubRegistry};

    const PC: u64 = 0x1100;
    const SRC: u64 = 0x4000;
    const DST: u64 = 0x8000;

    fn env_fixture(rms: bool, turns: u64, fast: bool) -> Machine {
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        mem.map_region(SRC, 0x4000);
        mem.map_region(DST, 0x4000);
        let code: Vec<_> = envelope_words(rms)
            .iter()
            .flat_map(|w| w.to_le_bytes())
            .collect();
        mem.write_bytes(PC, &code).unwrap();
        mem.write_u32(PC + code.len() as u64, 0xd65f03c0).unwrap();
        let cfg = DST + 0x2000;
        for (off, v) in [(0x14, 0.75f32), (0x18, 0.5f32)] {
            mem.write_u32(cfg + off, v.to_bits()).unwrap();
        }
        mem.write_u32(cfg + 0x20, 19).unwrap();
        for i in 0..turns {
            let state = DST + 24 * i;
            mem.write_u32(
                SRC + 4 * i,
                ([0.75f32, -0.05, 0.2, 0.0, -0.9][i as usize % 5]).to_bits(),
            )
            .unwrap();
            mem.write_u32(state, ([0.2f32, 0.8, 0.22, 0.11][i as usize % 4]).to_bits())
                .unwrap();
            mem.write_u32(
                state + 4,
                ([0.001f32, 2.0, 2.0, 0.0][i as usize % 4]).to_bits(),
            )
            .unwrap();
            mem.write_u32(
                state + if rms { 12 } else { 16 },
                [8i32, 9, 0, -1][i as usize % 4] as u32,
            )
            .unwrap();
        }
        let mut cpu = CpuState::new(PC, 0x3000);
        cpu.x[12] = SRC;
        cpu.x[13] = turns;
        cpu.x[14] = DST + if rms { 12 } else { 16 };
        cpu.x[22] = cfg;
        cpu.x[30] = super::super::EXIT_SENTINEL;
        for i in 0..7 {
            cpu.fp[i] = 0x1234_5678_0000_0000 | (0.125f32.to_bits() as u64);
            cpu.fp_hi[i] = 0xdead_beef_fedc_0000 + i as u64;
        }
        cpu.fp[0] = (0.00001f32).to_bits() as u64;
        cpu.fp[1] = (0.0f32).to_bits() as u64;
        cpu.fp[2] = (0.0f32).to_bits() as u64;
        cpu.x[7] = 0x0800_0091;
        cpu.fp_system_register(0xd51b_4427).unwrap();
        let mut machine = Machine::new(cpu, mem, StubRegistry::new(), vec![]);
        machine.fast_audio_dsp = fast;
        machine.fast_instruction_slice = true;
        machine
    }
    #[test]
    fn envelope_fusion_scalar_parity() {
        for rms in [true, false] {
            for budget in [
                20, 21, 22, 23, 24, 25, 26, 27, 28, 30, 41, 57, 79, 128, 256, 512,
            ] {
                let (mut a, mut b) = (env_fixture(rms, 8, false), env_fixture(rms, 8, true));
                a.memory.reservation = Some((DST + 12, 4));
                b.memory.reservation = a.memory.reservation;
                let ra = a.try_unobserved_core::<true>(budget);
                let rb = b.try_unobserved_core::<true>(budget);
                assert_eq!(ra, rb, "rms={rms} budget={budget}");
                assert_eq!(
                    format!("{:?}", a.cpu),
                    format!("{:?}", b.cpu),
                    "rms={rms} budget={budget}"
                );
                assert_eq!(a.steps, b.steps);
                assert_eq!(a.memory.reservation, b.memory.reservation);
                assert_eq!(a.memory.read_bytes(DST, 192), b.memory.read_bytes(DST, 192));
            }
        }
        for rms in [true, false] {
            let mut m = env_fixture(rms, 8, true);
            assert!(try_envelope_loop(&mut m.cpu, &mut m.memory, 256, rms) > 0);
            assert_eq!(m.cpu.x[13], 0);
        }
    }
    #[test]
    fn envelope_fusion_guard_atomicity() {
        for rms in [true, false] {
            for mode in 0..6 {
                let mut m = env_fixture(rms, 8, true);
                match mode {
                    0 => m.cpu.x[12] = SRC - 4,
                    1 => m.cpu.x[14] = 0x3000,
                    2 => m.cpu.x[14] = m.cpu.x[22] + 0x20,
                    3 => {
                        m.memory.write_u32(SRC, f32::NAN.to_bits()).unwrap();
                    }
                    4 => {
                        m.memory.write_u32(PC + 4, 0xd503201f).unwrap();
                    }
                    _ => {
                        m.cpu.x[5] = 1 << 24;
                        m.cpu.fp_system_register(0xd51b4405).unwrap();
                    }
                }
                let cpu = format!("{:?}", m.cpu);
                let bytes = m.memory.read_bytes(DST, 192);
                assert_eq!(try_envelope_loop(&mut m.cpu, &mut m.memory, 256, rms), 0);
                assert_eq!(format!("{:?}", m.cpu), cpu);
                assert_eq!(m.memory.read_bytes(DST, 192), bytes);
            }
        }
    }
    #[test]
    #[ignore = "isolated envelope loop throughput benchmark"]
    fn envelope_benchmark() {
        use std::{hint::black_box, time::Instant};
        for rms in [true, false] {
            let mut rates = [Vec::new(), Vec::new()];
            for fast in [false, true, false, true, false, true] {
                let mut m = env_fixture(rms, 8, fast);
                let initial = m.cpu.clone();
                let before = Instant::now();
                let start = m.steps;
                for _ in 0..20000 {
                    m.cpu = initial.clone();
                    black_box(m.try_unobserved_core::<true>(256).unwrap());
                }
                let ns = before.elapsed().as_nanos() as f64 / (m.steps - start) as f64;
                rates[fast as usize].push(ns);
            }
            for a in &mut rates {
                a.sort_by(f64::total_cmp);
            }
            eprintln!(
                "envelope {} scalar {:.3}ns/op fused {:.3}ns/op speedup {:.2}x",
                if rms { "RMS" } else { "peak" },
                rates[0][1],
                rates[1][1],
                rates[0][1] / rates[1][1]
            );
        }
    }
    fn fixture(iterations: u32, fast: bool) -> Machine {
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 0x1000);
        m.map_region(SRC, 0x4000);
        m.map_region(DST, 0x4000);
        m.write_bytes(PC, &EXPECTED).unwrap();
        m.write_u32(PC + BYTES as u64, 0xd65f_03c0).unwrap();
        for i in 0..4096 {
            let a = ((i % 79) as f32 - 40.) / 31.;
            let b = i as f32 * 0.00017 - 0.02;
            m.write_u32(SRC + i * 4, a.to_bits()).unwrap();
            m.write_u32(DST + i * 4, b.to_bits()).unwrap();
        }
        let mut c = CpuState::new(PC, 0x3000);
        c.x[8] = (1 << 60) | u64::from(iterations);
        c.x[19] = SRC;
        c.x[20] = DST;
        c.x[30] = super::super::EXIT_SENTINEL;
        c.fp[0] = 0xface_feed_0000_0000 | (-0.625f32).to_bits() as u64;
        c.fp[2] = 0xdead_beef_0000_0000 | 0.03125f32.to_bits() as u64;
        c.fp_hi[1] = 0xfedc_ba98_7654_3210;
        c.fp_hi[3] = 0xdead_beef_89ab_cdef;
        c.fp_hi[4] = 0x1357_9bdf_2468_ace0;
        c.n = true;
        c.c = true;
        c.v = true;
        // Seed writable FPSR status so register comparison detects clobbers.
        c.x[7] = 0x0800_0091;
        c.fp_system_register(0xd51b_4427).unwrap();
        let mut machine = Machine::new(c, m, StubRegistry::new(), vec![]);
        machine.fast_audio_dsp = fast;
        machine.fast_instruction_slice = true;
        machine
    }

    fn eq_state(a: &Machine, b: &Machine) {
        assert_eq!(format!("{:?}", a.cpu), format!("{:?}", b.cpu));
        assert_eq!(a.steps, b.steps);
        assert_eq!(a.memory.reservation, b.memory.reservation);
        for at in [SRC, DST] {
            assert_eq!(a.memory.read_bytes(at, 128), b.memory.read_bytes(at, 128));
        }
    }

    fn matrix_fixture(count: u32, fast: bool) -> Machine {
        let mut m = fixture(count, fast);
        m.memory.write_bytes(PC, &MATRIX_EXPECTED).unwrap();
        m.memory
            .write_u32(PC + MATRIX_BYTES as u64, 0xd65f_03c0)
            .unwrap();
        m.cpu.fp[1] = 0x1111_2222_0000_0000 | 0.375f32.to_bits() as u64;
        m.cpu.fp[3] = 0x3333_4444_0000_0000 | (-0.25f32).to_bits() as u64;
        m.cpu.fp_hi[4] = 0xabcd_1234_5678_0234;
        m.cpu.fp_hi[5] = 0x1111_2222_3333_4444;
        m.cpu.fp_hi[6] = 0x1234_5678_9abc_def0;
        m
    }

    #[test]
    fn stereo_matrix_fusion_matches_scalar_for_partial_budgets_and_registers() {
        for count in [1, 2, 4, 8] {
            for budget in [1, 71, 72, 73, 143, 144, 145, 288] {
                let (mut a, mut b) = (matrix_fixture(count, false), matrix_fixture(count, true));
                a.memory.reservation = Some((DST + 16, 8));
                b.memory.reservation = a.memory.reservation;
                assert_eq!(
                    a.try_unobserved_core::<true>(budget),
                    b.try_unobserved_core::<true>(budget)
                );
                eq_state(&a, &b);
                assert_eq!(a.memory.read_bytes(DST, 256), b.memory.read_bytes(DST, 256));
            }
        }
        let mut m = matrix_fixture(4, true);
        assert_eq!(try_matrix_loop(&mut m.cpu, &mut m.memory, 143), 72);
        assert_eq!((m.cpu.x[8], m.cpu.pc), (3, PC));
        assert_eq!(try_matrix_loop(&mut m.cpu, &mut m.memory, 216), 216);
        assert_eq!((m.cpu.x[8], m.cpu.pc), (0, PC + MATRIX_BYTES as u64));
    }

    #[test]
    fn stereo_matrix_guard_refuses_alias_fault_nonfinite_and_nonmatching_code() {
        for variant in 0..9 {
            let mut m = matrix_fixture(2, true);
            match variant {
                0 => m.cpu.x[20] = SRC + 4,
                1 => m.cpu.x[20] = PC + 8,
                2 => m.cpu.x[19] = SRC - 4,
                3 => m.cpu.x[20] = DST + 0x3ffc,
                4 => {
                    m.cpu.x[5] = 1 << 24;
                    m.cpu.fp_system_register(0xd51b_4405).unwrap();
                }
                5 => m.memory.write_u32(PC + 8, 0xd503_201f).unwrap(),
                6 => m.memory.write_u32(SRC, f32::NAN.to_bits()).unwrap(),
                7 => m.cpu.fp[3] = f32::INFINITY.to_bits() as u64,
                _ => {
                    m.cpu.fp[1] = f32::MAX.to_bits() as u64;
                    m.memory.write_u32(SRC, 2f32.to_bits()).unwrap();
                }
            }
            let before = format!("{:?}", m.cpu);
            let dst = m.memory.read_bytes(DST, 128);
            assert_eq!(try_matrix_loop(&mut m.cpu, &mut m.memory, 72), 0);
            assert_eq!(format!("{:?}", m.cpu), before);
            assert_eq!(m.memory.read_bytes(DST, 128), dst);
        }
        for bad in [SRC - 4, DST + 0x3ffc] {
            let (mut a, mut b) = (matrix_fixture(2, false), matrix_fixture(2, true));
            if bad < SRC {
                a.cpu.x[19] = bad;
                b.cpu.x[19] = bad;
            } else {
                a.cpu.x[20] = bad;
                b.cpu.x[20] = bad;
            }
            assert_eq!(
                a.try_unobserved_core::<true>(144),
                b.try_unobserved_core::<true>(144)
            );
            eq_state(&a, &b);
        }
        let mut m = matrix_fixture(2, true);
        m.set_instruction_observer(Some(|_, _| {}));
        assert_eq!(m.try_unobserved_core::<true>(144).unwrap(), 0);
        assert_eq!(m.cpu.pc, PC);
        let mut m = matrix_fixture(2, true);
        m.native_block = Some((PC + 4, 1, |_, _| None));
        assert_eq!(m.try_audio_dsp_candidate(MATRIX_FIRST_WORD, 144), 0);
    }

    #[test]
    fn exact_fusion_retires_full_iterations_and_matches_scalar() {
        for count in [1, 2, 4, 8, 24] {
            for budget in [39, 40, 41, 79, 80, 81, 127, 256] {
                let (mut a, mut b) = (fixture(count, false), fixture(count, true));
                a.memory.reservation = Some((DST + 16, 8));
                b.memory.reservation = a.memory.reservation;
                let ra = a.try_unobserved_core::<true>(budget);
                let rb = b.try_unobserved_core::<true>(budget);
                assert_eq!(ra, rb);
                eq_state(&a, &b);
            }
        }
        let mut m = fixture(4, true);
        let done = try_stereo_loop(&mut m.cpu, &mut m.memory, 119);
        assert_eq!(done, 80);
        assert_eq!((m.cpu.x[8], m.cpu.pc), (2, PC));
        assert_eq!(try_stereo_loop(&mut m.cpu, &mut m.memory, 80), 80);
        assert_eq!((m.cpu.x[8], m.cpu.pc), (0, PC + BYTES as u64));
    }

    #[test]
    fn guard_refuses_overlap_fault_nondefault_fp_and_modified_code() {
        for variant in 0..7 {
            let mut m = fixture(2, true);
            match variant {
                0 => m.cpu.x[20] = SRC + 4,
                1 => m.cpu.x[20] = PC + 8,
                2 => m.cpu.x[19] = SRC - 4,
                3 => m.cpu.x[20] = DST + 0x3ffc,
                4 => {
                    m.cpu.x[5] = 1 << 24;
                    m.cpu.fp_system_register(0xd51b_4405).unwrap();
                }
                5 => m.memory.write_u32(PC + 8, 0xd503_201f).unwrap(),
                _ => m.memory.write_u32(SRC, f32::NAN.to_bits()).unwrap(),
            }
            let before = format!("{:?}", m.cpu);
            let dst = m.memory.read_bytes(DST, 128);
            assert_eq!(try_stereo_loop(&mut m.cpu, &mut m.memory, 40), 0);
            assert_eq!(format!("{:?}", m.cpu), before);
            assert_eq!(m.memory.read_bytes(DST, 128), dst);
        }
    }

    #[test]
    fn fault_fallback_and_observer_preserve_original_path() {
        for bad in [SRC - 4, DST + 0x3ffc] {
            let (mut a, mut b) = (fixture(2, false), fixture(2, true));
            if bad < SRC {
                a.cpu.x[19] = bad;
                b.cpu.x[19] = bad;
            } else {
                a.cpu.x[20] = bad;
                b.cpu.x[20] = bad;
            }
            assert_eq!(
                a.try_unobserved_core::<true>(80),
                b.try_unobserved_core::<true>(80)
            );
            eq_state(&a, &b);
        }
        let mut m = fixture(2, true);
        m.set_instruction_observer(Some(|_, _| {}));
        assert_eq!(m.try_unobserved_core::<true>(80).unwrap(), 0);
        assert_eq!(m.cpu.pc, PC);
    }

    #[test]
    #[ignore = "isolated interpreter throughput benchmark; run explicitly"]
    fn stereo_gain_add_microbenchmark() {
        use std::{hint::black_box, time::Instant};
        const N: u32 = 256;
        let mut rates = [Vec::new(), Vec::new()];
        for pass in 0..=7 {
            for i in 0..2 {
                let which = (i + pass) % 2;
                let mut m = fixture(N, which != 0);
                let start = Instant::now();
                let mut retired = 0;
                for _ in 0..40 {
                    m.cpu.pc = PC;
                    m.cpu.x[8] = N as u64;
                    m.cpu.x[19] = SRC;
                    m.cpu.x[20] = DST;
                    while m.cpu.pc < PC + BYTES as u64 {
                        let remaining = (N as u64 * WORDS as u64 - (m.steps - retired)) as u32;
                        let n = m.try_unobserved_core::<true>(remaining.min(256)).unwrap();
                        assert_ne!(n, 0);
                    }
                    retired += (N as usize * WORDS) as u64;
                    assert_eq!(m.steps, retired);
                }
                black_box(&m.memory);
                if pass != 0 {
                    rates[which].push(start.elapsed().as_secs_f64() * 1e9 / retired as f64);
                }
            }
        }
        for (i, values) in rates.iter_mut().enumerate() {
            values.sort_by(f64::total_cmp);
            println!(
                "stereo DSP fusion={} median_ns_per_guest_instruction={:.3} samples={values:?}",
                i,
                values[values.len() / 2]
            );
        }
    }

    fn pcm_fixture(iterations: u32, fast: bool, tail: bool, stride: i64) -> Machine {
        let mut m = fixture(iterations, fast);
        let code = if tail {
            TAIL_EXPECTED.as_slice()
        } else {
            PCM_EXPECTED.as_slice()
        };
        m.memory.write_bytes(PC, code).unwrap();
        m.memory
            .write_u32(PC + code.len() as u64, 0xd65f_03c0)
            .unwrap();
        let data = [
            32767.0f32,
            32768.,
            -32768.,
            -32769.,
            32766.9,
            -32767.9,
            1e30,
            -1e30,
            0.,
            -0.,
            f32::MIN_POSITIVE,
            -f32::MIN_POSITIVE,
        ];
        for i in 0..4096 {
            m.memory
                .write_u32(SRC + 4 * i, data[i as usize % data.len()].to_bits())
                .unwrap();
        }
        m.cpu.fp[0] = 0xbeef_beef_0000_0000 | 1.0f32.to_bits() as u64;
        m.cpu.x[0] = if stride < 0 { DST + 4096 } else { DST };
        m.cpu.x[1] = if stride < 0 { SRC + 4096 } else { SRC };
        if tail {
            m.cpu.x[9] = (2 * stride) as u64;
            m.cpu.x[10] = (4 * stride) as u64;
            m.cpu.x[11] = 32767;
            m.cpu.x[12] = (-32768i32) as u32 as u64;
        } else {
            for i in 1..4 {
                m.cpu.x[8 + i] = (i as i64 * stride) as u64;
                m.cpu.x[11 + i] = (i as i64 * stride) as u64;
            }
            m.cpu.x[2] = (16 * stride) as u64;
            m.cpu.x[15] = (8 * stride) as u64;
            m.cpu.x[16] = 32767;
            m.cpu.x[17] = (-32768i32) as u32 as u64;
        }
        m
    }

    fn eq_pcm(a: &Machine, b: &Machine) {
        eq_state(a, b);
        for at in [SRC, DST, 0x1000] {
            let len = if at == 0x1000 { 4096 } else { 0x4000 };
            assert_eq!(a.memory.read_bytes(at, len), b.memory.read_bytes(at, len));
        }
    }

    #[test]
    fn pcm_matches_scalar_for_signed_strides_aliases_and_partial_budgets() {
        for tail in [false, true] {
            for stride in [1, 2, -1] {
                for n in [1, 4, 8] {
                    for budget in [11, 12, 35, 36, 37, 71, 72, 73, 239, 256] {
                        let (mut a, mut b) = (
                            pcm_fixture(n, false, tail, stride),
                            pcm_fixture(n, true, tail, stride),
                        );
                        a.memory.reservation = Some((a.cpu.x[0], 2));
                        b.memory.reservation = a.memory.reservation;
                        assert_eq!(
                            a.try_unobserved_core::<true>(budget),
                            b.try_unobserved_core::<true>(budget)
                        );
                        eq_pcm(&a, &b);
                    }
                }
            }
        }
        // Loads precede every store, so overlapping src/dst and overlapping
        // destination lanes must still behave exactly like the guest.
        for alias in 0..3 {
            let (mut a, mut b) = (
                pcm_fixture(4, false, false, 1),
                pcm_fixture(4, true, false, 1),
            );
            for m in [&mut a, &mut b] {
                if alias == 0 {
                    m.cpu.x[0] = SRC + 2;
                }
                if alias == 1 {
                    m.cpu.x[12] = 0;
                    m.cpu.x[13] = 0;
                    m.cpu.x[14] = 0;
                }
                if alias == 2 {
                    m.cpu.x[0] = SRC;
                }
            }
            assert_eq!(
                a.try_unobserved_core::<true>(144),
                b.try_unobserved_core::<true>(144)
            );
            eq_pcm(&a, &b);
        }
        let mut m = pcm_fixture(2, true, false, 1);
        assert_eq!(try_pcm_loop(&mut m.cpu, &mut m.memory, 35), 0);
        assert_eq!(try_pcm_loop(&mut m.cpu, &mut m.memory, 36), 36);
        assert_eq!((m.cpu.pc, m.cpu.x[8]), (PC, 1));
        assert_eq!(
            m.memory.read_bytes(DST, 8).unwrap(),
            [0xff, 0x7f, 0xff, 0x7f, 0, 0x80, 0, 0x80]
        );
        assert_eq!(try_pcm_loop(&mut m.cpu, &mut m.memory, 36), 36);
        assert_eq!((m.cpu.pc, m.cpu.x[8]), (PC + PCM_BYTES as u64, 0));
    }

    #[test]
    fn pcm_nonfinite_invalid_code_and_fault_fallback_is_exact() {
        for tail in [false, true] {
            for variant in 0..8 {
                let (mut a, mut b) = (
                    pcm_fixture(3, false, tail, 1),
                    pcm_fixture(3, true, tail, 1),
                );
                for m in [&mut a, &mut b] {
                    match variant {
                        0 => m.memory.write_u32(SRC, f32::NAN.to_bits()).unwrap(),
                        1 => m.memory.write_u32(SRC, f32::INFINITY.to_bits()).unwrap(),
                        2 => m.cpu.fp[0] = f32::INFINITY.to_bits() as u64,
                        3 => m.cpu.x[1] = SRC - 2,
                        4 => m.cpu.x[0] = DST + 0x3fff,
                        5 => m.cpu.x[0] = PC + 8,
                        6 => {
                            m.cpu.x[5] = 1 << 24;
                            m.cpu.fp_system_register(0xd51b_4405).unwrap();
                        }
                        _ => m.memory.write_u32(PC + 4, 0xd503_201f).unwrap(),
                    }
                }
                let before = format!("{:?}", b.cpu);
                assert_eq!(try_pcm_loop(&mut b.cpu, &mut b.memory, 256), 0);
                assert_eq!(format!("{:?}", b.cpu), before);
                assert_eq!(
                    a.try_unobserved_core::<true>(80),
                    b.try_unobserved_core::<true>(80)
                );
                eq_pcm(&a, &b);
            }
        }
        // First iteration valid, next source operand faults. Retire only the
        // verified prefix, leaving the following precise scalar fault.
        let (mut a, mut b) = (
            pcm_fixture(4, false, false, 1),
            pcm_fixture(4, true, false, 1),
        );
        for m in [&mut a, &mut b] {
            m.cpu.x[1] = SRC + 0x3ff0;
            m.cpu.x[2] = 0x5000; // next iteration beyond mapped buffers
        }
        assert_eq!(
            a.try_unobserved_core::<true>(144),
            b.try_unobserved_core::<true>(144)
        );
        eq_pcm(&a, &b);
    }

    #[test]
    #[ignore = "isolated interpreter throughput benchmark; run explicitly"]
    fn pcm_gain_clamp_microbenchmark() {
        use std::{hint::black_box, time::Instant};
        const N: u32 = 256;
        let mut rates = [Vec::new(), Vec::new()];
        for pass in 0..=7 {
            for j in 0..2 {
                let which = (pass + j) % 2;
                let mut m = pcm_fixture(N, which != 0, false, 1);
                let start = Instant::now();
                let mut retired = 0;
                for _ in 0..40 {
                    m.cpu.pc = PC;
                    m.cpu.x[8] = N as u64;
                    m.cpu.x[0] = DST;
                    m.cpu.x[1] = SRC;
                    while m.cpu.pc < PC + PCM_BYTES as u64 {
                        let remaining = (N as u64 * PCM_WORDS as u64 - (m.steps - retired)) as u32;
                        assert_ne!(
                            m.try_unobserved_core::<true>(remaining.min(256)).unwrap(),
                            0
                        );
                    }
                    retired += (N as usize * PCM_WORDS) as u64;
                    assert_eq!(m.steps, retired);
                }
                black_box(&m.memory);
                if pass != 0 {
                    rates[which].push(start.elapsed().as_secs_f64() * 1e9 / retired as f64);
                }
            }
        }
        for (i, values) in rates.iter_mut().enumerate() {
            values.sort_by(f64::total_cmp);
            println!(
                "PCM gain/clamp fusion={} median_ns_per_guest_instruction={:.3} samples={values:?}",
                i,
                values[values.len() / 2]
            );
        }
    }

    #[test]
    #[ignore = "isolated interpreter throughput benchmark; run explicitly"]
    fn nonmatching_audio_dispatch_microbenchmark() {
        use std::{hint::black_box, time::Instant};
        // Alternate enabled/disabled in the same process, on the same machine
        // and instruction cache, to isolate dispatch overhead from CPU load.
        let integer = [
            0x9100_0400,
            0xaa00_03e3,
            0xca01_0063,
            0xf100_0421,
            0x54ff_ff81,
            0xd65f_03c0,
        ];
        let scalar = [
            0x2d40_0400,
            0x6d41_0c02,
            0x1e21_0804,
            0x1e21_4085,
            0x1f02_0404,
            0x2d00_1424,
            0x1e63_0844,
            0x1e61_4085,
            0x1f63_1444,
            0x6d01_1424,
            0xf100_0442,
            0x54ff_fea1,
            0xd65f_03c0,
        ];
        const N: u64 = 150_000;
        for (kind, words, count) in [
            ("integer", &integer[..], 5 * N + 1),
            ("scalar_fp", &scalar[..], 12 * N + 1),
        ] {
            let mut m = fixture(1, false);
            m.memory
                .write_bytes(
                    PC,
                    &words
                        .iter()
                        .flat_map(|w| u32::to_le_bytes(*w))
                        .collect::<Vec<_>>(),
                )
                .unwrap();
            let mut results = [Vec::new(), Vec::new()];
            for pass in 0..=12 {
                for j in 0..2 {
                    let i = (j + pass) % 2;
                    m.fast_audio_dsp = i != 0;
                    let args = if kind == "integer" {
                        [0, black_box(N), 0]
                    } else {
                        [SRC, DST, black_box(N)]
                    };
                    let before = m.steps;
                    let start = Instant::now();
                    let ret = m.call_guest_callback(PC, &args, &[], count + 1);
                    let elapsed = start.elapsed().as_secs_f64() * 1e9 / count as f64;
                    assert_eq!(m.steps - before, count);
                    assert_eq!(
                        ret,
                        Ok(if kind == "integer" {
                            N as i64
                        } else {
                            SRC as i64
                        })
                    );
                    if pass != 0 {
                        results[i].push(elapsed);
                    }
                }
            }
            for (i, samples) in results.iter_mut().enumerate() {
                let raw = samples.clone();
                samples.sort_by(f64::total_cmp);
                println!(
                    "nonmatching audio dispatch {kind} fusion={i} median_ns={:.3} raw={raw:?}",
                    samples[samples.len() / 2]
                );
            }
        }
    }
}
