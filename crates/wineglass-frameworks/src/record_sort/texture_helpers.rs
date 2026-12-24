//! Signature-checked image filter leaf helpers. Operate on the guest's own
//! color values and lookup table and preserve the leaf ABI, including FP
//! temporaries/flags. Unusual FP modes or operands use the interpreter.
use wineglass_runtime::{CpuState, GuestMemory};

pub(super) const FUNCS: [(u64, usize, u32); 3] = [
    (0x10027e2d8, 0x78, 0x0ab8d51a), // BarycentricLerp3
    (0x10027e350, 0x60, 0xd4f8b2cb), // RGBA2YUVA
    (0x10027e3b0, 0xa0, 0xb06bb357), // IsDifferent
];
const SHIFT_TABLE: u64 = 0x102891cf8;
const RGBA_TABLE: u64 = 0x103520b70;

pub(super) fn verified(mem: &GuestMemory) -> bool {
    std::env::var_os("WINEGLASS_DISABLE_FAST_HBX_HELPERS").is_none()
        && FUNCS.iter().all(|&(addr, len, crc)| {
            mem.read_bytes(addr, len)
                .is_ok_and(|b| crc32fast::hash(&b) == crc)
        })
        && mem.read_u64(SHIFT_TABLE).ok() == Some(16u64 | (8u64 << 32))
}

#[inline]
fn data<const N: usize>(mem: &GuestMemory, addr: u64) -> Option<[u8; N]> {
    if let Some(b) = mem.page_slice(addr, N) {
        b.try_into().ok()
    } else {
        mem.read_bytes(addr, N).ok()?.try_into().ok()
    }
}
#[inline]
fn float(bytes: &[u8], offset: usize) -> f32 {
    f32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}
#[inline]
fn set_s(cpu: &mut CpuState, i: usize, v: f32) {
    cpu.fp[i] = u64::from(v.to_bits());
    cpu.fp_hi[i] = 0;
}
#[inline]
fn compare_finite(cpu: &mut CpuState, a: f32, b: f32) {
    cpu.n = a < b;
    cpu.z = a == b;
    cpu.c = a >= b;
    cpu.v = false;
}

// For default FPCR only, integer colors are the exact inputs of RGBA2YUVA.
fn is_different(cpu: &mut CpuState, mem: &GuestMemory) -> Option<()> {
    let a = data::<16>(mem, cpu.x[0])?;
    let b = data::<16>(mem, cpu.x[1])?;
    let mut differences = [0.0f32; 4];
    for k in 0..4 {
        let x = float(&a, k * 4);
        let y = float(&b, k * 4);
        if !x.is_finite() || !y.is_finite() || x.fract() != 0.0 || y.fract() != 0.0 {
            return None;
        }
        let d = x - y;
        if !d.is_finite() {
            return None;
        }
        differences[k] = d;
    }
    let abs = |d: f32| if d < 0.0 { -d } else { d };
    let a = abs(differences[0]);
    set_s(cpu, 0, a);
    // MOVI V1.2S, #0x43, LSL #24 sets both lanes.
    cpu.fp[1] = 0x4300000043000000;
    cpu.fp_hi[1] = 0;
    compare_finite(cpu, a, 128.0);
    if a > 128.0 {
        cpu.x[0] = 1;
        return Some(());
    }
    let y = abs(differences[1]);
    set_s(cpu, 0, y);
    cpu.x[8] = 45.0f32.to_bits() as u64;
    set_s(cpu, 1, 45.0);
    compare_finite(cpu, y, 45.0);
    if y > 45.0 {
        cpu.x[0] = 1;
        return Some(());
    }
    let u = abs(differences[2]);
    set_s(cpu, 1, u);
    set_s(cpu, 0, 6.0);
    compare_finite(cpu, u, 6.0);
    if u > 6.0 {
        cpu.x[0] = 1;
        return Some(());
    }
    let v = abs(differences[3]);
    set_s(cpu, 1, v);
    set_s(cpu, 2, -differences[3]);
    compare_finite(cpu, v, 6.0);
    cpu.x[0] = u64::from(v > 6.0);
    Some(())
}

fn rgba_to_yuva(cpu: &mut CpuState, mem: &mut GuestMemory) -> Option<()> {
    let p = cpu.x[0] as u32;
    let a = p >> 24;
    let r = (p >> 16) & 255;
    let g = (p >> 8) & 255;
    let b = p & 255;
    let x12 = RGBA_TABLE + u64::from(g) * 4;
    let x8 = RGBA_TABLE + u64::from(b) * 4;
    let y = mem.read_u32(RGBA_TABLE + u64::from(r) * 4).ok()?;
    let u = mem.read_u32(x12 + 0x400).ok()?;
    let v = mem.read_u32(x8 + 0x800).ok()?;
    let values = [
        a as f32, y as f32, u as f32, v as f32, r as f32, g as f32, b as f32,
    ];
    let mut bytes = [0u8; 28];
    for (out, v) in bytes.chunks_exact_mut(4).zip(values) {
        out.copy_from_slice(&v.to_le_bytes());
    }
    mem.write_bytes(cpu.x[1], &bytes).ok()?;
    cpu.x[8] = x8;
    cpu.x[9] = u64::from(r);
    cpu.x[10] = u64::from(g);
    cpu.x[11] = u64::from(b);
    cpu.x[12] = x12;
    set_s(cpu, 0, g as f32);
    set_s(cpu, 1, b as f32);
    Some(())
}

fn barycentric(cpu: &mut CpuState, mem: &GuestMemory) -> Option<()> {
    if mem.read_u64(SHIFT_TABLE).ok()? != 16u64 | (8u64 << 32) {
        return None;
    }
    let w = [0, 1, 2].map(|i| f32::from_bits(cpu.fp[i] as u32));
    if w.iter()
        .any(|&v| !(0.0..=1.0).contains(&v) || (v != 0.0 && v < 1.0 / 65536.0))
    {
        return None;
    }
    let bytes = [
        data::<28>(mem, cpu.x[0])?,
        data::<28>(mem, cpu.x[1])?,
        data::<28>(mem, cpu.x[2])?,
    ];
    let mut channels = [[0f32; 4]; 3];
    for i in 0..3 {
        for (c, off) in [0, 16, 20, 24].into_iter().enumerate() {
            let v = float(&bytes[i], off);
            if !(0.0..=255.0).contains(&v) || v.fract() != 0.0 {
                return None;
            }
            channels[i][c] = v;
        }
    }
    // Same sequence as the guest's one multiply followed by two FMADD/FMLA.
    let values = [0, 1, 2, 3].map(|i| {
        let ab = channels[0][i].mul_add(w[0], channels[1][i] * w[1]);
        channels[2][i].mul_add(w[2], ab)
    });
    let packed = values.map(|v| v as i32 as u32);
    let x8 = (packed[0] << 24) | (packed[1] << 16);
    let x9 = (packed[2] << 8) | packed[3];
    cpu.x[8] = u64::from(x8);
    cpu.x[9] = u64::from(x9);
    cpu.x[10] = u64::from(packed[3]);
    cpu.x[0] = u64::from(x8 | x9);
    // Values left in S0..S4 by the final blue-channel operations.
    set_s(cpu, 0, values[3]);
    set_s(cpu, 1, channels[2][3]);
    // S2 is the untouched third weight. Preserve all its lanes.
    set_s(cpu, 3, channels[0][3]);
    set_s(cpu, 4, channels[1][3]);
    Some(())
}

pub(super) fn run(kind: usize, cpu: &mut CpuState, mem: &mut GuestMemory) -> bool {
    if cpu.fp_control_register() != 0 {
        return false;
    }
    let result = match kind {
        0 => barycentric(cpu, mem),
        1 => rgba_to_yuva(cpu, mem),
        2 => is_different(cpu, mem),
        _ => None,
    };
    if result.is_some() {
        use std::sync::atomic::{AtomicBool, Ordering};
        static SEEN: [AtomicBool; 3] = [const { AtomicBool::new(false) }; 3];
        if !SEEN[kind].load(Ordering::Relaxed) {
            SEEN[kind].store(true, Ordering::Relaxed);
            eprintln!(
                "[wineglass:runtime] native HBX helper active: {}",
                ["lerp", "RGBA conversion", "color comparison"][kind]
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
    fn write_floats(mem: &mut GuestMemory, p: u64, v: &[f32]) {
        let bytes: Vec<_> = v.iter().flat_map(|x| x.to_le_bytes()).collect();
        mem.write_bytes(p, &bytes).unwrap();
    }
    #[test]
    fn hbx_barycentric_exact_pixels_and_registers() {
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 0x1000);
        m.map_region(SHIFT_TABLE, 8);
        m.write_u64(SHIFT_TABLE, 16u64 | (8u64 << 32)).unwrap();
        write_floats(&mut m, 0x1000, &[255., 0., 0., 0., 200., 100., 20.]);
        write_floats(&mut m, 0x1100, &[127., 0., 0., 0., 100., 200., 40.]);
        write_floats(&mut m, 0x1200, &[63., 0., 0., 0., 0., 0., 60.]);
        let mut cpu = CpuState::default();
        cpu.x[0] = 0x1000;
        cpu.x[1] = 0x1100;
        cpu.x[2] = 0x1200;
        cpu.x[30] = 0x7890;
        cpu.fp[0] = 0.5f32.to_bits() as u64;
        cpu.fp[1] = 0.25f32.to_bits() as u64;
        cpu.fp[2] = 0.25f32.to_bits() as u64;
        cpu.n = true;
        assert!(run(0, &mut cpu, &mut m));
        assert_eq!(cpu.x[0], 0xaf7d6423);
        assert_eq!(cpu.x[8], 0xaf7d0000);
        assert_eq!(cpu.x[9], 0x6423);
        assert_eq!(cpu.x[10], 35);
        assert_eq!(cpu.fp[0], 35f32.to_bits() as u64);
        assert!(cpu.n);
        assert_eq!(cpu.pc, 0x7890);
    }
    #[test]
    fn hbx_rgba_and_difference_thresholds() {
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 0x1000);
        m.map_region(RGBA_TABLE, 0xc00);
        m.write_u32(RGBA_TABLE + 10 * 4, 17).unwrap();
        m.write_u32(RGBA_TABLE + 0x400 + 20 * 4, 25).unwrap();
        m.write_u32(RGBA_TABLE + 0x800 + 30 * 4, 35).unwrap();
        let mut cpu = CpuState::default();
        cpu.x[0] = 0xff0a141e;
        cpu.x[1] = 0x1000;
        assert!(run(1, &mut cpu, &mut m));
        let b = m.read_bytes(0x1000, 28).unwrap();
        assert_eq!(
            (0..7).map(|i| float(&b, i * 4)).collect::<Vec<_>>(),
            [255., 17., 25., 35., 10., 20., 30.]
        );
        assert_eq!(cpu.fp[0], 20f32.to_bits() as u64);
        write_floats(&mut m, 0x1100, &[127., 62., 19., 41.]);
        cpu.x[0] = 0x1000;
        cpu.x[1] = 0x1100;
        assert!(run(2, &mut cpu, &mut m));
        assert_eq!(cpu.x[0], 0);
        assert!(cpu.z);
        write_floats(&mut m, 0x1100, &[127., 62., 19., 42.]);
        cpu.x[0] = 0x1000;
        assert!(run(2, &mut cpu, &mut m));
        assert_eq!(cpu.x[0], 1);
        assert!(cpu.c && !cpu.z);
        write_floats(&mut m, 0x1100, &[127., 62., 19., f32::NAN]);
        cpu.x[0] = 0x1000;
        assert!(!run(2, &mut cpu, &mut m));
        assert_eq!(cpu.x[0], 0x1000);
    }
}
