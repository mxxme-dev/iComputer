//! Exact, budgeted A64 integer-loop reductions. No binary or guest data
//! modifications except the ordinary architecturally required stores.
use super::{CpuState, GuestMemory};

const BIT_FIRST: u32 = 0x1acb258d;
const INDEX_FIRST: u32 = 0xb940016c;
const LEN1_FIRST: u32 = 0x11000421;
const LEN2_FIRST: u32 = 0x110004a5;

const BIT: [u32; 6] = [
    BIT_FIRST,  // LSR W13, W12, W11
    0x331f79cd, // BFI W13, W14, #1, #31
    0x9100056b, // ADD X11, X11, #1
    0xaa0d03ee, // MOV X14, X13
    0xeb0b015f, // CMP X10, X11
    0x54ffff61, // B.NE to first
];
const INDEX: [u32; 8] = [
    INDEX_FIRST, // LDR W12, [X11]
    0x5ac0018c,  // RBIT W12, W12
    0xb800454c,  // STR W12, [X10], #4
    0xf8296b0b,  // STR X11, [X24, X9]
    0x91002129,  // ADD X9, X9, #8
    0xaa0a03eb,  // MOV X11, X10
    0xeb09011f,  // CMP X8, X9
    0x54ffff21,  // B.NE to first
];
const LEN1: [u32; 5] = [
    LEN1_FIRST, // ADD W1, W1, #1
    0x53017cfe, // LSR W30, W7, #1
    0x710004ff, // CMP W7, #1
    0xaa1e03e7, // MOV X7, X30
    0x54ffff88, // B.HI to first
];
const LEN2: [u32; 5] = [
    LEN2_FIRST, // ADD W5, W5, #1
    0x53017cc7, // LSR W7, W6, #1
    0x710004df, // CMP W6, #1
    0xaa0703e6, // MOV X6, X7
    0x54ffff88, // B.HI to first
];

#[inline]
pub(super) fn span(first: u32) -> Option<usize> {
    match first {
        BIT_FIRST => Some(24),
        INDEX_FIRST => Some(32),
        LEN1_FIRST | LEN2_FIRST => Some(20),
        _ => None,
    }
}

fn matches(mem: &GuestMemory, pc: u64, words: &[u32]) -> bool {
    let Some(end) = pc.checked_add((words.len() * 4) as u64) else {
        return false;
    };
    (pc..end)
        .step_by(4)
        .zip(words)
        .all(|(at, &word)| mem.read_u32(at).ok() == Some(word))
}

pub(super) fn try_loop(first: u32, cpu: &mut CpuState, mem: &mut GuestMemory, budget: u32) -> u32 {
    match first {
        BIT_FIRST if budget >= 6 && matches(mem, cpu.pc, &BIT) => reversed_bits(cpu, budget),
        INDEX_FIRST if budget >= 8 && matches(mem, cpu.pc, &INDEX) => {
            reversed_index(cpu, mem, budget)
        }
        LEN1_FIRST if budget >= 5 && matches(mem, cpu.pc, &LEN1) => {
            bit_length(cpu, budget, 1, 7, 30)
        }
        LEN2_FIRST if budget >= 5 && matches(mem, cpu.pc, &LEN2) => {
            bit_length(cpu, budget, 5, 6, 7)
        }
        _ => 0,
    }
}

// Compose a low bit sequence in reverse order. Restrict to contiguous,
// nonwrapping indexes inside the actual 32-bit source word.
fn reversed_bits(cpu: &mut CpuState, budget: u32) -> u32 {
    let (index, limit) = (cpu.x[11], cpu.x[10]);
    if index >= limit || limit > 32 {
        return 0;
    }
    let n = ((limit - index) as u32).min(budget / 6);
    let slice = ((cpu.x[12] as u32) >> index).reverse_bits() >> (32 - n);
    let out = (cpu.x[14] as u32).checked_shl(n).unwrap_or(0) | slice;
    let next = index + u64::from(n);
    cpu.x[13] = u64::from(out);
    cpu.x[14] = u64::from(out);
    cpu.x[11] = next;
    cpu.set_flags_sub(limit, next, limit.wrapping_sub(next), 64);
    if next == limit {
        cpu.pc += 24;
    }
    n * 6
}

fn bit_length(cpu: &mut CpuState, budget: u32, count: usize, source: usize, scratch: usize) -> u32 {
    let original = cpu.x[source] as u32;
    let n = (32 - original.leading_zeros()).max(1).min(budget / 5);
    let prior = original >> (n - 1);
    let out = original.checked_shr(n).unwrap_or(0);
    cpu.x[count] = u64::from((cpu.x[count] as u32).wrapping_add(n));
    cpu.x[source] = u64::from(out);
    cpu.x[scratch] = u64::from(out);
    cpu.set_flags_sub(u64::from(prior), 1, u64::from(prior).wrapping_sub(1), 32);
    if prior <= 1 {
        cpu.pc += 20;
    }
    n * 5
}

// In-place reversal with a parallel index of source addresses. Bound the
// host work and preflight both complete, disjoint mapped spans. Guest stores
// cannot change the ongoing loop or each other's source data. Ordinary memory
// writes retain exclusive-monitor and instruction-cache invalidation.
fn reversed_index(cpu: &mut CpuState, mem: &mut GuestMemory, budget: u32) -> u32 {
    let (src, offset, limit) = (cpu.x[11], cpu.x[9], cpu.x[8]);
    if src != cpu.x[10] || offset >= limit || (limit - offset) % 8 != 0 {
        return 0;
    }
    let n = ((limit - offset) / 8).min(u64::from(budget / 8)).min(1024);
    let (Some(src_end), Some(dst), Some(code_end)) = (
        src.checked_add(n * 4),
        cpu.x[24].checked_add(offset),
        cpu.pc.checked_add(32),
    ) else {
        return 0;
    };
    let Some(dst_end) = dst.checked_add(n * 8) else {
        return 0;
    };
    let overlaps = |a: u64, b: u64, c: u64, d: u64| a < d && c < b;
    if overlaps(src, src_end, dst, dst_end)
        || overlaps(src, src_end, cpu.pc, code_end)
        || overlaps(dst, dst_end, cpu.pc, code_end)
        || !mem.is_mapped(src, n * 4)
        || !mem.is_mapped(dst, n * 8)
    {
        return 0;
    }
    let Ok(mut data) = mem.read_bytes(src, (n * 4) as usize) else {
        return 0;
    };
    let mut pointers = Vec::with_capacity((n * 8) as usize);
    let mut last = 0;
    for (i, chunk) in data.chunks_exact_mut(4).enumerate() {
        last = u32::from_le_bytes(chunk.try_into().unwrap()).reverse_bits();
        chunk.copy_from_slice(&last.to_le_bytes());
        pointers.extend_from_slice(&(src + (i as u64) * 4).to_le_bytes());
    }
    // Both mapped ranges are validated above; writes cannot fault according
    // to GuestMemory::write_bytes's only recoverable failure condition.
    if mem.write_bytes(src, &data).is_err() {
        return 0;
    }
    mem.write_bytes(dst, &pointers)
        .expect("preflighted nonoverlapping span");
    cpu.x[12] = u64::from(last);
    cpu.x[10] = src_end;
    cpu.x[11] = src_end;
    let next = offset + n * 8;
    cpu.x[9] = next;
    cpu.set_flags_sub(limit, next, limit.wrapping_sub(next), 64);
    if next == limit {
        cpu.pc = code_end;
    }
    (n * 8) as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Machine, StubRegistry};

    const PC: u64 = 0x1ff0;
    const DATA: u64 = 0x4000;
    fn fixture(words: &[u32]) -> Machine {
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x2000);
        mem.map_region(DATA, 0x4000);
        for (i, word) in words.iter().enumerate() {
            mem.write_u32(PC + i as u64 * 4, *word).unwrap();
        }
        let mut cpu = CpuState::new(PC, 0x2000);
        cpu.n = true;
        cpu.v = true;
        cpu.fp[1] = 1234;
        let mut machine = Machine::new(cpu, mem, StubRegistry::new(), vec![]);
        machine.fast_bit_reverse = false;
        machine.fast_instruction_slice = true;
        machine
    }

    fn parity(words: &[u32], budget: u32, setup: impl Fn(&mut Machine)) {
        let (mut native, mut scalar) = (fixture(words), fixture(words));
        setup(&mut native);
        setup(&mut scalar);
        let retired = try_loop(words[0], &mut native.cpu, &mut native.memory, budget);
        assert!(retired > 0 && retired <= budget);
        assert_eq!(
            scalar.try_unobserved_core::<true>(retired).unwrap(),
            retired
        );
        assert_eq!(format!("{:?}", native.cpu), format!("{:?}", scalar.cpu));
        assert_eq!(
            native.memory.read_bytes(DATA, 0x4000),
            scalar.memory.read_bytes(DATA, 0x4000)
        );
        assert_eq!(native.memory.reservation, scalar.memory.reservation);
    }

    #[test]
    fn reversed_bits_matches_scalar_for_partial_iterations_and_full_word() {
        for source in [0u64, 1, 0xffff_ffff, 0xdead_beef, 0x1234_5678_aaaa_5555] {
            for index in [0, 1, 7, 16, 31] {
                for budget in [6, 11, 12, 35, 191, 192, 257] {
                    parity(&BIT, budget, |m| {
                        m.cpu.x[10] = 32;
                        m.cpu.x[11] = index;
                        m.cpu.x[12] = source;
                        m.cpu.x[14] = 0x1234_5678_2345_6789;
                    });
                }
            }
        }
    }

    #[test]
    fn bit_length_counts_and_flags_match_scalar() {
        for words in [&LEN1[..], &LEN2[..]] {
            let (count, source) = if words[0] == LEN1_FIRST {
                (1, 7)
            } else {
                (5, 6)
            };
            for value in [0u64, 1, 2, 3, 0x7fff_ffff, 0x8000_0000, u64::MAX] {
                for budget in [5, 9, 10, 55, 159, 160, 300] {
                    parity(words, budget, |m| {
                        m.cpu.x[count] = 0xffff_fffe;
                        m.cpu.x[source] = value;
                    });
                }
            }
        }
    }

    #[test]
    fn in_place_index_preserves_bytes_registers_and_monitor() {
        for budget in [8, 15, 16, 63, 64, 129] {
            parity(&INDEX, budget, |m| {
                m.cpu.x[8] = 80;
                m.cpu.x[9] = 8;
                m.cpu.x[10] = DATA + 0xffc;
                m.cpu.x[11] = DATA + 0xffc;
                m.cpu.x[24] = DATA + 0x2000;
                for i in 0..9 {
                    m.memory
                        .write_u32(DATA + 0xffc + i * 4, 0xdead_beef ^ i as u32)
                        .unwrap();
                }
                m.memory.reservation = Some((DATA + 0xffc, 4));
            });
        }
    }

    #[test]
    fn mutated_or_unsafe_loops_decline_without_state_changes() {
        let mut m = fixture(&INDEX);
        m.cpu.x[8] = 32;
        m.cpu.x[10] = DATA;
        m.cpu.x[11] = DATA;
        m.cpu.x[24] = DATA; // overlaps input/output
        let before = format!("{:?}", m.cpu);
        assert_eq!(try_loop(INDEX_FIRST, &mut m.cpu, &mut m.memory, 64), 0);
        assert_eq!(format!("{:?}", m.cpu), before);
        m.cpu.x[24] = DATA + 0x2000;
        m.memory.write_u32(PC + 4, 0xd503201f).unwrap();
        assert_eq!(try_loop(INDEX_FIRST, &mut m.cpu, &mut m.memory, 64), 0);
    }

    #[test]
    fn runtime_dispatch_preserves_steps_and_rejects_boundaries() {
        let (mut native, mut scalar) = (fixture(&BIT), fixture(&BIT));
        for m in [&mut native, &mut scalar] {
            m.cpu.x[10] = 17;
            m.cpu.x[12] = 0xabcdef;
        }
        native.fast_bit_reverse = true;
        assert_eq!(native.try_unobserved_core::<true>(24).unwrap(), 24);
        assert!(native.fast_bit_reverse_seen);
        assert_eq!(scalar.try_unobserved_core::<true>(24).unwrap(), 24);
        assert_eq!(native.steps, scalar.steps);
        assert_eq!(format!("{:?}", native.cpu), format!("{:?}", scalar.cpu));

        // Exact candidate must decline when an interior hook could otherwise
        // change the architectural path. No instruction has retired yet.
        let mut m = fixture(&BIT);
        m.cpu.x[10] = 17;
        m.cpu.x[12] = 0xabcdef;
        m.native_block = Some((PC + 4, 1, |_, _| None));
        let before = format!("{:?}", m.cpu);
        assert_eq!(m.try_bit_reverse_candidate(BIT_FIRST, 24), 0);
        assert_eq!(format!("{:?}", m.cpu), before);
        m.native_block = None;
        m.set_indexed_native_calls(vec![PC + 8], Box::new(|_, _, _| false));
        assert_eq!(m.try_bit_reverse_candidate(BIT_FIRST, 24), 0);
        assert_eq!(format!("{:?}", m.cpu), before);
    }
}
