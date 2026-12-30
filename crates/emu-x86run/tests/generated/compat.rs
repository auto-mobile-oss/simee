//! The tests of [`super`] for 32-bit code of a program (compatibility mode, flat segments), which the generator takes
//! since #6113: the same programs both ways, over the same pages, below 4 GiB.
//!
//! What is its own here: `inc` and `dec` in one byte, `mov` between the accumulator and an address, a stack of 4-byte
//! slots, and addresses that wrap at 4 GiB, with FS's and GS's base added.

use super::*;

static PLACES: [Place; 3] = [
    LOW_32,
    // Addresses whose upper bit is set, which 64 bits would extend with ones.
    Place { code: 0xf000_1000, data: 0xff00_0000 },
    Place { code: 0x0900_1000, data: 0x8000_0000 },
];
const LOW_32: Place = Place { code: CODE, data: 0x50_0000 };

const COMPAT: CodeMode = CodeMode(1 | 3 << 2 | CodeMode::FLAT | CodeMode::SSE);

/// Ring 3 in compatibility mode, with registers that often point at data.
fn state(r: &mut Random, place: Place) -> CpuState {
    let mut s = CpuState::reset(true);
    let data = Segment { selector: 0x2b, attrs: 0xc0f3, limit: u32::MAX, base: 0 };
    s.seg = [data; 6];
    s.seg[seg::CS] = Segment { selector: 0x23, attrs: 0xc0fb, ..data };
    s.msr.efer = efer::LMA | efer::LME;
    s.cr0 = cr0::PE | cr0::PG | cr0::WP;
    s.cr4 = cr4::SMAP | cr4::OSFXSR | if r.one_in(8) { 0 } else { cr4::OSXMMEXCPT };
    floats(r, &mut s.fpu.0);
    s.rflags = rflags::ONE | rflags::IF | r.next() & rflags::ARITHMETIC;
    for reg in &mut s.gpr[..8] {
        *reg = match r.below(8) {
            0..=3 => place.data + r.below(PAGES * 4096),
            4 => r.below(80),
            5 => r.next() & 0xffff_ffff,
            6 => [0, 1, 0xffff_ffff, 0xffff_fff8, 0x7fff_ffff, 0x8000_0000][r.below(6) as usize],
            _ => place.data + 4096 - r.below(20),
        };
    }
    if !r.one_in(4) {
        s.gpr[4] = place.data + 4096 + 4 * r.below(800);
    }
    // Some with a base that only reaches the data by wrapping at 4 GiB.
    for n in [seg::FS, seg::GS] {
        s.seg[n].base = [place.data, place.data + 0x800, 0, place.data.wrapping_neg() & 0xffff_ffff][r.below(4) as usize];
    }
    assert_eq!(s.code_mode(), COMPAT);
    s.rip = place.code;
    s
}

/// An instruction the generator takes in 32-bit code.
fn instruction(r: &mut Random) -> Vec<u8> {
    loop {
        let mut b = Vec::new();
        match r.below(20) {
            0 | 1 => b.push(0x66),
            2 => b.push(0xf0),
            3 => b.push(0xf3),
            4 => b.push([0x64, 0x65][r.below(2) as usize]),
            5 => b.push([0x26, 0x2e, 0x36, 0x3e][r.below(4) as usize]),
            6 => b.push(0xf2),
            _ => {}
        }
        // What differs from 64-bit code gets more than its share.
        match r.below(12) {
            0 => b.push(0x40 | r.below(16) as u8),
            1 => b.push(0x50 | r.below(16) as u8),
            2 => b.push([0xa0, 0xa1, 0xa2, 0xa3][r.below(4) as usize]),
            3 => b.push([0x68, 0x6a, 0x8f, 0xc9, 0xff][r.below(5) as usize]),
            4 | 5 => b.push(0x0f),
            6 if r.one_in(3) => b.extend([0x0f, 0x38]),
            7 if r.one_in(5) => b.extend([0x0f, 0x3a]),
            8 if r.one_in(3) => b.push(0xd8 | r.below(8) as u8),
            _ => {}
        }
        if b.last().is_none_or(|&b| matches!(b, 0x0f | 0x38 | 0x3a | 0x66 | 0x26 | 0x2e | 0x36 | 0x3e | 0x64 | 0x65 | 0xf0 | 0xf2 | 0xf3)) {
            b.push(r.next() as u8);
        }
        let modrm = r.next() as u8;
        b.push(if modrm >> 6 == 2 && !r.one_in(8) { modrm & 0x7f } else { modrm });
        if modrm < 0xc0 && modrm & 7 == 4 {
            b.push(if r.one_in(3) { r.next() as u8 } else { 0x20 | r.below(8) as u8 });
        }
        let small = [0, 0, 1, 4, 8, 0x10, 0x40, 0x7f, 0x80, 0xfc, 0xff, r.next() as u8];
        b.push(small[r.below(small.len() as u64) as usize]);
        b.extend(if r.one_in(3) { [0, 0, 0, 0, 0, 0, 0] } else { r.next().to_le_bytes()[..7].try_into().expect("7 bytes") });
        b.truncate(15);
        let Ok(insn) = decode(&offered(), Mode::Bits32, &b, CODE) else { continue };
        b.truncate(insn.len());
        if insn.mem().is_some() && insn.form().cpuid_features().contains(&Feature::SHA) && amd() {
            continue;
        }
        if taken(&b) {
            return b;
        }
    }
}

fn taken(bytes: &[u8]) -> bool {
    let key = Key { pc: CODE, frame: CODE, mode: COMPAT };
    generate(HostCpu::default(), &offered(), &key, None, bytes, &mut Unit::default()).is_ok()
}

/// Jumps, calls and returns between the instructions, most of them to instructions.
fn joined(r: &mut Random, parts: &mut [Vec<u8>], start: u64) {
    let mut to = vec![None; parts.len()];
    for (part, to) in parts.iter_mut().zip(&mut to) {
        // jcc, jmp, call, ret, ret 8, and a jump and a call by a register that holds an address in the program
        let bytes: &[u8] = match r.below(14) {
            0..=2 => &[0x0f, 0x80 | r.below(16) as u8, 0, 0, 0, 0],
            3 => &[0xe9, 0, 0, 0, 0],
            4 => &[0xe8, 0, 0, 0, 0],
            5 => &[0xc3],
            6 => &[0xb8, 0, 0, 0, 0, 0xff, 0xe0],
            7 => &[0xb8, 0, 0, 0, 0, 0xff, 0xd0],
            8 => &[0xc2, 8, 0],
            _ => continue,
        };
        *part = bytes.to_vec();
        *to = matches!(bytes.len(), 5..).then_some(r.next());
    }
    let mut at = vec![start];
    for p in parts.iter() {
        at.push(at[at.len() - 1] + p.len() as u64);
    }
    for (n, part) in parts.iter_mut().enumerate() {
        let Some(pick) = to[n] else { continue };
        let target = at[(pick % at.len() as u64) as usize];
        if part.len() == 7 {
            part[1..5].copy_from_slice(&(target as u32).to_le_bytes());
        } else {
            let field = part.len() - 4;
            let from = at[n] + field as u64 + 4;
            part[field..].copy_from_slice(&(target.wrapping_sub(from) as u32).to_le_bytes());
        }
    }
}

fn programs(count: u64, seed: u64, len: u64, jumps: bool) -> Seen {
    let times = std::env::var("EMU_X86_PROGRAMS").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
    let mut cpu = Cpu::new();
    cpu.places = &PLACES;
    let mut other = World::new();
    for n in 0..count * times {
        let mut r = Random(seed ^ n.wrapping_mul(0x2545_f491_4f6c_dd1d));
        let mut parts: Vec<Vec<u8>> = (0..1 + r.below(len)).map(|_| instruction(&mut r)).collect();
        let place = PLACES[r.below(PLACES.len() as u64) as usize];
        let mut start = state(&mut r, place);
        if r.one_in(4) {
            start.rip += 4096 - r.below(4 * len);
        }
        cpu.aim(place);
        if jumps {
            joined(&mut r, &mut parts, start.rip);
        }
        aimed(&mut r, &mut parts, start.rip, place.data..place.data + PAGES * 4096, Mode::Bits32);
        let fill = r.next();
        compare(&mut cpu, &mut other, place, &parts, &start, fill, &mut r);
    }
    println!("{:?}", cpu.seen);
    cpu.seen
}

#[test]
fn single_32_bit_instructions_do_what_the_interpreter_does() {
    let seen = programs(40_000, 21, 1, false);
    assert!(seen.faults > 1000 && seen.misses > 5000 && seen.blocks > 30_000, "{seen:?}");
}

#[test]
fn programs_of_32_bit_code_do_what_the_interpreter_does() {
    let seen = programs(20_000, 22, 12, false);
    assert!(seen.faults > 1000 && seen.blocks > 10_000, "{seen:?}");
}

#[test]
fn programs_of_32_bit_code_with_jumps_do_what_the_interpreter_does() {
    let seen = programs(20_000, 23, 16, true);
    assert!(seen.linked > 1_000 && seen.requests > 200 && seen.known > 1_000, "{seen:?}");
}
