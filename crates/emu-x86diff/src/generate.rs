//! Makes cases: a state and up to 8 instructions, from a seed.
//!
//! The first instruction is mostly of the form asked for. Its registers are chosen so that its memory
//! operands land where [`values::target`] wants them, and the memory there holds operands worth having.

use emu_x86dec::{Form, Insn, Mem, Mode, Op, Operand, Reg};

use crate::case::{CODE, Case, FCW, FSW, FTW, MAX_INSTRUCTIONS, MXCSR, ST};
use crate::forms::{self, Encoding, Group, ModRm, decode_alike, group, no_answer};
use crate::layout::{self, PAGE, selector};
use crate::rng::Rng;
use crate::undefined;
use crate::values;

/// A register nothing has chosen a value for on purpose may still get one.
#[derive(Default)]
struct Chosen(u16);

impl Chosen {
    fn has(&self, n: usize) -> bool {
        self.0 & 1 << n != 0
    }

    fn add(&mut self, n: usize) {
        self.0 |= 1 << n;
    }
}

/// The forms a case may use after the one it is about.
pub struct Generator {
    mode: Mode,
    others: Vec<&'static Encoding>,
}

impl Generator {
    /// Cases in `mode` whose other instructions are of the groups in `with`.
    pub fn new(mode: Mode, with: &[Group]) -> Generator {
        let others = forms::forms(mode)
            .values()
            .filter(|encodings| sample(mode, &encodings[0]).is_some_and(|i| with.contains(&group(&i)) && !forms::runs_alone(&i)))
            .filter_map(|encodings| encodings.first())
            .collect();
        Generator { mode, others }
    }

    /// The case for `form`, by `seed`: always the same one. `None` when the form has no encoding in this
    /// mode or no case of it can be compared.
    pub fn case(&self, form: Form, seed: u64) -> Option<Case> {
        let encodings = forms::forms(self.mode).get(&form)?;
        // A try fails when the prefixes picked make another instruction, or a later one would use what
        // an earlier one left undefined.
        (0..32).find_map(|n| self.attempt(form, encodings, &mut Rng::new(Rng::derive(seed, n))))
    }

    fn attempt(&self, form: Form, encodings: &'static [Encoding], rng: &mut Rng) -> Option<Case> {
        let mut case = Case::new(self.mode, rng.chance(25));
        registers(&mut case, rng);
        let mut chosen = Chosen::default();
        chosen.add(4);
        let count = if rng.chance(60) { 1 } else { 2 + rng.below(MAX_INSTRUCTIONS as u64 - 1) as usize };
        let about = if rng.chance(70) { 0 } else { rng.below(count as u64) as usize };
        let mut branches = Vec::new();
        for n in 0..count {
            let start = case.code.len();
            let insn = if n == about {
                let encoding = &encodings[rng.below(encodings.len() as u64) as usize];
                let insn = instruction(&mut case, encoding, &mut chosen, rng)?;
                if insn.form() != form || no_answer(&insn).is_some() {
                    return None;
                }
                insn
            } else {
                // One that doesn't fit is left out.
                let encoding = rng.pick(&self.others);
                let Some(insn) = instruction(&mut case, encoding, &mut chosen, rng) else { continue };
                if no_answer(&insn).is_some() {
                    case.code.truncate(start);
                    continue;
                }
                insn
            };
            if insn.operand(0).is_some_and(|o| matches!(o, Operand::Near(_))) {
                branches.push((start, insn.len()));
            }
            if undefined::is_used(&case.instructions()) {
                if n <= about {
                    return None;
                }
                case.code.truncate(start);
                branches.retain(|&(at, _)| at != start);
            }
        }
        for (start, len) in branches {
            aim(&mut case, start, len, rng);
        }
        Some(case)
    }
}

/// The encoding's plainest instruction.
fn sample(mode: Mode, e: &Encoding) -> Option<Insn> {
    let mut bytes = e.start(0);
    match e.modrm {
        ModRm::None => {}
        ModRm::Memory(regs) => bytes.push((regs.trailing_zeros() as u8) << 3),
        ModRm::Register(all) => bytes.push(0xc0 | all.trailing_zeros() as u8),
    }
    decode_alike(mode, &bytes, CODE)
}

/// Why no case has `form`, if so ([`forms::no_answer`]).
pub fn never_made(mode: Mode, form: Form) -> Option<&'static str> {
    forms::forms(mode).get(&form).and_then(|e| sample(mode, &e[0])).and_then(|insn| no_answer(&insn))
}

/// The group of `form`, from any mode that has it.
pub fn group_of(form: Form) -> Option<Group> {
    [Mode::Bits64, Mode::Bits32, Mode::Bits16]
        .into_iter()
        .find_map(|mode| forms::forms(mode).get(&form).and_then(|e| sample(mode, &e[0])))
        .map(|insn| group(&insn))
}

/// A whole state at random.
fn registers(case: &mut Case, rng: &mut Rng) {
    let wide = case.mode == Mode::Bits64;
    for n in 0..16 {
        case.gpr[n] = match rng.below(4) {
            0 => values::target(rng, 8, wide),
            _ => values::number(rng),
        };
    }
    case.gpr[1] = if rng.chance(50) { values::count(rng) | rng.u64() << 32 & rng.below(2).wrapping_neg() } else { case.gpr[1] };
    case.gpr[4] = if rng.chance(75) { 0x4000 + (rng.below(0x2000) & !7) } else { values::target(rng, 8, wide) };
    if !wide {
        // What the upper halves hold after a switch to 64-bit mode isn't defined (SDM 1 3.4.1.1).
        case.gpr.iter_mut().for_each(|r| *r &= 0xffff_ffff);
        case.gpr[8..].fill(0);
    }
    if case.mode == Mode::Bits16 {
        // What a 16-bit stack leaves above SP isn't the case's to choose (`layout::FRAME`).
        case.gpr[4] &= 0xffff;
    }
    use emu_x86cpu::rflags as f;
    case.rflags = f::ONE | rng.u64() & f::ARITHMETIC;
    for (flag, percent) in [(f::IF, 80), (f::DF, 20), (f::AC, 4), (f::TF, 2), (f::NT, 3), (f::ID, 5)] {
        if rng.chance(percent) {
            case.rflags |= flag;
        }
    }
    if rng.chance(10) {
        case.rflags |= rng.below(4) << 12;
    }
    case.at = match rng.below(100) {
        // The last instruction may cross into the other code page, or run into one that isn't there.
        0..=5 => 0x2000 - 1 - rng.below(20),
        6..=9 => 0x3000 - 1 - rng.below(20),
        _ => CODE + rng.below(0x400),
    };
    case.fs_base = if rng.chance(80) { rng.below(0x2000) } else { values::target(rng, 8, wide) };
    case.gs_base = if rng.chance(80) { rng.below(0x2000) } else { values::target(rng, 8, wide) };
    // KVM and `wrfsbase` refuse one that isn't canonical.
    for base in [&mut case.fs_base, &mut case.gs_base] {
        if !emu_x86walk::is_canonical(*base, false) {
            *base = 0;
        }
    }
    if !wide && !case.kernel && rng.chance(8) {
        use selector as s;
        let n = rng.below(4) as usize;
        case.data[n] = rng.pick(&[s::USER_SMALL, s::USER_DOWN, s::USER_READ_ONLY, 0]);
    }
}

/// x87 and SSE registers at random, with exceptions unmasked now and then.
fn floats(case: &mut Case, rng: &mut Rng) {
    for n in 0..8 {
        let value = values::extended(rng);
        case.fpu.0[ST + 16 * n..][..10].copy_from_slice(&value);
    }
    let last = if case.mode == Mode::Bits64 { 16 } else { 8 };
    for n in 0..last {
        let value = values::vector(rng);
        case.xmm_mut(n).copy_from_slice(&value);
    }
    let masks = if rng.chance(85) { 0x3f } else { rng.below(0x40) };
    let rounding = rng.below(4) << 10 | rng.pick(&[0, 2, 3]) << 8;
    case.fpu.0[FCW..FCW + 2].copy_from_slice(&((masks | rounding) as u16 | 0x40).to_le_bytes());
    // TOP and the condition codes; no exception is pending.
    let status = rng.below(8) << 11 | rng.u64() & 0x4700;
    case.fpu.0[FSW..FSW + 2].copy_from_slice(&(status as u16).to_le_bytes());
    case.fpu.0[FTW] = if rng.chance(50) { 0xff } else { rng.u64() as u8 };
    let sticky = if rng.chance(20) { rng.below(0x40) } else { 0 };
    let masks = if rng.chance(85) { 0x3f } else { rng.below(0x40) };
    let flush = if rng.chance(15) { rng.pick(&[1 << 6, 1 << 15, 1 << 15 | 1 << 6]) } else { 0 };
    let mxcsr = sticky | masks << 7 | rng.below(4) << 13 | flush;
    // An exception whose sticky bit is set and mask clear isn't pending: SSE raises at the next one.
    case.fpu.0[MXCSR..MXCSR + 4].copy_from_slice(&(mxcsr as u32).to_le_bytes());
}

/// The value of a general register, or a part of one.
fn value(case: &Case, r: Reg) -> u64 {
    if !r.is_gpr() {
        return 0;
    }
    let whole = case.gpr[r.full_register().number()];
    match r.size() {
        1 if matches!(r, Reg::AH | Reg::CH | Reg::DH | Reg::BH) => whole >> 8 & 0xff,
        1 => whole & 0xff,
        2 => whole & 0xffff,
        4 => whole & 0xffff_ffff,
        _ => whole,
    }
}

/// Sets the low `size` bytes of register `n`.
fn set(case: &mut Case, n: usize, size: u8, value: u64) {
    let mask = if size >= 8 { u64::MAX } else { (1 << (8 * size)) - 1 };
    case.gpr[n] = case.gpr[n] & !mask | value & mask;
}

/// The base a segment adds.
fn segment_base(case: &Case, seg: Reg) -> u64 {
    match seg {
        Reg::FS => case.fs_base,
        Reg::GS => case.gs_base,
        Reg::DS if case.mode != Mode::Bits64 => layout::segment(case.data[0]).base,
        Reg::ES if case.mode != Mode::Bits64 => layout::segment(case.data[1]).base,
        _ => 0,
    }
}

/// Where the operand is with the registers as they are.
fn linear(case: &Case, m: &Mem) -> u64 {
    let at = segment_base(case, m.seg).wrapping_add(m.offset(|r| value(case, r)));
    if case.mode == Mode::Bits64 { at } else { at & 0xffff_ffff }
}

/// Appends one instruction with this encoding and gives the registers and memory it uses their values.
fn instruction(case: &mut Case, e: &Encoding, chosen: &mut Chosen, rng: &mut Rng) -> Option<Insn> {
    let start = case.code.len();
    let insn = encode(case, e, chosen, rng);
    if insn.is_none() {
        case.code.truncate(start);
    }
    insn
}

fn encode(case: &mut Case, e: &Encoding, chosen: &mut Chosen, rng: &mut Rng) -> Option<Insn> {
    let mode = case.mode;
    let start = case.code.len();
    let pc = case.at + start as u64;
    let mut bytes = Vec::with_capacity(15);
    if rng.chance(6) {
        bytes.push(rng.pick(&[0x26, 0x2e, 0x36, 0x3e, 0x64, 0x65]));
    }
    if rng.chance(4) && !e.prefix.contains(&0x67) {
        bytes.push(0x67);
    }
    if rng.chance(2) {
        bytes.push(rng.pick(&[0x66, 0xf2, 0xf3]));
    }
    // A string instruction's repeat prefixes, and LOCK where it means something.
    let string = e.map.is_empty() && matches!(e.opcode, 0x6c..=0x6f | 0xa4..=0xa7 | 0xaa..=0xaf);
    if string && rng.chance(60) {
        bytes.push(rng.pick(&[0xf3, 0xf2]));
    }
    if matches!(e.modrm, ModRm::Memory(_)) && rng.chance(8) {
        bytes.push(0xf0);
    }
    let rex = if mode == Mode::Bits64 && rng.chance(60) { rng.below(8) as u8 | 0x40 } else { 0 };
    bytes.extend(e.start(rex));
    let short = bytes.contains(&0x67) != (mode == Mode::Bits16) && mode != Mode::Bits64;
    // Where the displacement is, and its length.
    let mut displacement = (0, 0);
    match e.modrm {
        ModRm::None => {}
        ModRm::Register(all) => {
            let low = (0..64).cycle().skip(rng.below(64) as usize).find(|n| all & 1 << n != 0)?;
            bytes.push(0xc0 | low);
        }
        ModRm::Memory(regs) => {
            let reg = (0..8).cycle().skip(rng.below(8) as usize).find(|n| regs & 1 << n != 0)?;
            let (md, rm) = (rng.pick(&[0u8, 1, 1, 2]), rng.below(8) as u8);
            bytes.push(md << 6 | reg << 3 | rm);
            let mut plain = md == 0 && rm == if short { 6 } else { 5 };
            if !short && rm == 4 {
                let sib = rng.u64() as u8;
                bytes.push(sib);
                plain = md == 0 && sib & 7 == 5;
            }
            let len = match md {
                1 => 1,
                2 => 4,
                _ if plain => 4,
                _ => 0,
            };
            displacement = (bytes.len(), if short && len == 4 { 2 } else { len });
            bytes.resize(displacement.0 + displacement.1, 0);
            if md != 0 && rng.chance(70) {
                let small = if displacement.1 == 1 { rng.u64() } else { rng.below(0x200).wrapping_sub(0x100) };
                bytes[displacement.0..].copy_from_slice(&small.to_le_bytes()[..displacement.1]);
            }
        }
    }
    let whole = decode_alike(mode, &bytes, pc)?.len();
    if whole < bytes.len() || whole > 15 {
        return None;
    }
    let immediate = bytes.len()..whole;
    while bytes.len() < whole {
        let word = if whole - bytes.len() == 1 { values::count(rng) } else { values::number(rng) };
        let take = (whole - bytes.len()).min(8);
        bytes.extend(&word.to_le_bytes()[..take]);
    }
    let insn = decode_alike(mode, &bytes, pc).filter(|i| i.len() == whole)?;
    let wide = mode == Mode::Bits64;
    let mut again = false;
    for operand in insn.operands() {
        match operand {
            Operand::Mem(m) => {
                let mut size = u64::from(m.size).max(1);
                if matches!(insn.op(), Op::Bt | Op::Bts | Op::Btr | Op::Btc)
                    && let Some(Operand::Reg(r)) = insn.operand(1)
                    && !chosen.has(r.full_register().number())
                    && rng.chance(80)
                {
                    // A bit offset that stays near the operand.
                    set(case, r.full_register().number(), r.size() as u8, rng.below(256).wrapping_sub(128));
                    chosen.add(r.full_register().number());
                }
                if matches!(insn.op(), Op::Fxsave | Op::Fxrstor | Op::Fxsave64 | Op::Fxrstor64) {
                    size = 512;
                }
                let at = match rng.below(100) {
                    // Most vector operands have to be aligned.
                    0..80 if size >= 16 => values::target(rng, size, wide) & !15,
                    _ => values::target(rng, size, wide),
                };
                if let Some(new) = solve(case, &insn, &m, at, chosen, rng) {
                    bytes[displacement.0..displacement.0 + displacement.1].copy_from_slice(&new.to_le_bytes()[..displacement.1]);
                    again = true;
                }
            }
            Operand::Far { .. } => {
                // The offset, then the selector.
                let offset = code_target(case, rng);
                let at = immediate.start;
                let len = immediate.len() - 2;
                bytes[at..at + len].copy_from_slice(&offset.to_le_bytes()[..len]);
                bytes[at + len..].copy_from_slice(&code_selector(case, rng).to_le_bytes());
                again = true;
            }
            _ => {}
        }
    }
    let insn = if again { decode_alike(mode, &bytes, pc).filter(|i| i.len() == whole)? } else { insn };
    case.code.extend(&bytes);
    operands(case, &insn, chosen, rng);
    Some(insn)
}

/// Gives a register of `m` the value that puts the operand at `at`, or answers the displacement that
/// does. Neither when the registers are taken: the operand is then wherever it is.
fn solve(case: &mut Case, insn: &Insn, m: &Mem, at: u64, chosen: &mut Chosen, rng: &mut Rng) -> Option<u32> {
    let want = at.wrapping_sub(segment_base(case, m.seg));
    let fits = |d: u64| (d as i32 as i64 as u64 == d || m.addr_size < 8).then_some(d as u32);
    if m.rip_relative {
        // Only what is within 2 GiB can be reached.
        let near = if want < 1 << 31 { want } else { 0x4000 + rng.below(0x2000) };
        return fits(near.wrapping_sub(insn.next_pc()));
    }
    let number = |r: Option<Reg>| r.filter(|r| r.is_gpr()).map(|r| r.full_register().number());
    let (base, index) = (number(m.base), number(m.index));
    let now = m.offset(|r| value(case, r));
    let away = want.wrapping_sub(now);
    let result = match (base, index) {
        (None, None) => fits(want),
        (Some(b), i) if i != Some(b) && !chosen.has(b) => {
            let new = case.gpr[b].wrapping_add(away);
            set(case, b, m.addr_size, new);
            None
        }
        (_, Some(i)) if Some(i) != base && !chosen.has(i) && m.index.is_some_and(|r| r.size() > 1) => {
            // As near as the scale allows.
            let new = case.gpr[i].wrapping_add((away as i64 / i64::from(m.scale)) as u64);
            set(case, i, m.addr_size, new);
            None
        }
        _ => None,
    };
    base.into_iter().chain(index).for_each(|n| chosen.add(n));
    result
}

/// An address for control to go to: mostly `int3`s, clear of the case's own code.
fn code_target(case: &Case, rng: &mut Rng) -> u64 {
    match rng.below(100) {
        0..=87 => 0x1000 + rng.below(0x300),
        88..=91 => 0x4000 + rng.below(0x1000),
        92..=94 => 0x3000 + rng.below(0x1000),
        95..=96 => 0x8000 + rng.below(0x1000),
        97 if case.mode == Mode::Bits64 => layout::TOP_PAGE + PAGE,
        98 if case.mode == Mode::Bits64 => rng.u64(),
        _ => 0x1_0000 + rng.below(16),
    }
}

/// A code selector: the case's own, one of another mode or ring, or one that isn't code.
fn code_selector(case: &Case, rng: &mut Rng) -> u16 {
    use selector as s;
    if rng.chance(50) {
        return case.code_selector();
    }
    let any = [s::KERNEL_64, s::KERNEL_32, s::USER_32, s::USER_64, s::USER_16, s::KERNEL_16, s::CONFORMING_64, s::CALL_GATE | 3];
    if rng.chance(70) { rng.pick(&any) } else { data_selector(rng) }
}

fn data_selector(rng: &mut Rng) -> u16 {
    use selector as s;
    let all = [
        s::KERNEL_DATA,
        s::USER_DATA,
        s::USER_DATA,
        s::USER_SMALL,
        s::USER_DOWN,
        s::USER_READ_ONLY,
        s::USER_ABSENT,
        s::USER_EXECUTE_ONLY,
        s::USER_64,
        s::KERNEL_64,
        s::TSS,
        0,
        3,
        s::CALL_GATE,
        s::LDT,
        s::TSS_FREE,
        // Past the end.
        0xc8,
        0xfff8,
        // In the LDT, which is empty until `lldt`.
        s::LOCAL_DATA,
        s::LOCAL_64,
    ];
    if rng.chance(90) { rng.pick(&all) ^ if rng.chance(15) { rng.below(4) as u16 } else { 0 } } else { rng.u64() as u16 }
}

/// Writes `bytes` over what the case brings to memory at `at`.
fn put(case: &mut Case, at: u64, bytes: &[u8]) {
    let mapped = |a: u64| layout::Page::at(a).is_some_and(|(_, p)| p.rights != layout::Rights::Code);
    // The part that is there: no case says anything about the rest.
    let from = bytes.iter().enumerate().position(|(n, _)| mapped(at.wrapping_add(n as u64)));
    let Some(from) = from else { return };
    let len = (from..bytes.len()).take_while(|&n| mapped(at.wrapping_add(n as u64))).count();
    case.memory.push((at.wrapping_add(from as u64), bytes[from..from + len].to_vec()));
}

/// Values for what the instruction uses, now that it is known where that is.
fn operands(case: &mut Case, insn: &Insn, chosen: &mut Chosen, rng: &mut Rng) {
    let which = group(insn);
    if matches!(which, Group::Sse | Group::Mmx | Group::X87) && case.fpu == crate::case::fpu_default() {
        floats(case, rng);
    }
    let sp = if case.mode == Mode::Bits16 { case.gpr[4] & 0xffff } else { case.gpr[4] };
    if matches!(insn.op(), Op::Rdmsr | Op::Wrmsr) {
        // SYSENTER's three, EFER, STAR to FMASK, the bases, PAT, and one that no CPU has. Others count time or say
        // which host this is.
        let list = [0x174, 0x175, 0x176, 0xc000_0080, 0xc000_0081, 0xc000_0082, 0xc000_0083, 0xc000_0084];
        let more = [0xc000_0100, 0xc000_0101, 0xc000_0102, 0x277, 0x1234_5678];
        case.gpr[1] = if rng.chance(60) { rng.pick(&list) } else { rng.pick(&more) };
    }
    if which == Group::System && rng.chance(75) && system_operands(case, insn, rng) {
        if case.mode == Mode::Bits16 {
            // As in `registers`.
            case.gpr[4] &= 0xffff;
        }
        return;
    }
    let near = |o: Option<Operand>| matches!(o, Some(Operand::Reg(_) | Operand::Mem(_)));
    if insn.rep() || insn.repne() {
        if !chosen.has(1) {
            case.gpr[1] = match rng.below(100) {
                0..=79 => rng.below(40),
                80..=94 => rng.below(0x1000),
                _ => values::number(rng),
            };
        }
        chosen.add(1);
    }
    match insn.op() {
        Op::Div | Op::Idiv if rng.chance(65) => {
            // Small enough a dividend that the quotient often fits.
            case.gpr[2] = match rng.below(4) {
                0 | 1 => 0,
                2 => u64::MAX,
                _ => rng.below(100),
            };
            if insn.operand(0).is_some_and(|o| matches!(o, Operand::Reg(r) if r.size() == 1) || matches!(o, Operand::Mem(m) if m.size == 1))
            {
                set(case, 0, 2, if rng.chance(50) { rng.below(0x100) } else { rng.below(0x100).wrapping_neg() });
            }
        }
        Op::Jmp | Op::Call if near(insn.operand(0)) && !forms::is_far(insn) => {
            let to = code_target(case, rng);
            match insn.operand(0) {
                Some(Operand::Reg(r)) if !chosen.has(r.number()) => case.gpr[r.full_register().number()] = to,
                Some(Operand::Mem(m)) => put(case, linear(case, &m), &to.to_le_bytes()[..usize::from(m.size).min(8)]),
                _ => {}
            }
            return;
        }
        Op::Jmp | Op::Call if forms::is_far(insn) => {
            if let Some(m) = insn.mem() {
                let mut pointer = code_target(case, rng).to_le_bytes()[..usize::from(m.size).saturating_sub(2).min(8)].to_vec();
                pointer.extend(code_selector(case, rng).to_le_bytes());
                put(case, linear(case, &m), &pointer);
            }
            return;
        }
        Op::Ret => return put(case, sp, &code_target(case, rng).to_le_bytes()),
        Op::Retf | Op::Iret | Op::Iretd | Op::Iretq => {
            let size = match insn.form() {
                Form::Retfw | Form::Retfw_imm16 | Form::Iretw => 2,
                Form::Retfd | Form::Retfd_imm16 | Form::Iretd => 4,
                _ => 8,
            };
            let cs = code_selector(case, rng);
            let mut frame = vec![code_target(case, rng), cs.into()];
            if insn.op() != Op::Retf {
                frame.push(case.rflags ^ rng.u64() & emu_x86cpu::rflags::ARITHMETIC);
            } else if let Some(Operand::Imm(skip)) = insn.operand(0) {
                frame.extend(std::iter::repeat_n(0, skip as usize / size));
            }
            let ss =
                if rng.chance(70) { if cs & 3 == 3 { selector::USER_DATA } else { selector::KERNEL_DATA } } else { data_selector(rng) };
            frame.extend([values::target(rng, 8, case.mode == Mode::Bits64), ss.into()]);
            let bytes: Vec<u8> = frame.iter().flat_map(|v| v.to_le_bytes()[..size].to_vec()).collect();
            return put(case, sp, &bytes[..bytes.len().min(256)]);
        }
        Op::Popf | Op::Popfd | Op::Popfq => {
            let mut flags = rng.u64();
            if rng.chance(90) {
                flags &= !emu_x86cpu::rflags::TF;
            }
            return put(case, sp, &flags.to_le_bytes());
        }
        Op::Pop if insn.operand(0).is_some_and(|o| matches!(o, Operand::Reg(r) if r.is_segment_register())) => {
            return put(case, sp, &u64::from(data_selector(rng)).to_le_bytes());
        }
        Op::Cmpxchg | Op::Cmpxchg8b | Op::Cmpxchg16b if rng.chance(50) => {
            // What memory holds is what is compared with.
            let (a, d) = (case.gpr[0], case.gpr[2]);
            if let Some(m) = insn.mem() {
                let bytes = match (insn.op(), m.size) {
                    (Op::Cmpxchg8b, _) => [&a.to_le_bytes()[..4], &d.to_le_bytes()[..4]].concat(),
                    (Op::Cmpxchg16b, _) => [a.to_le_bytes(), d.to_le_bytes()].concat(),
                    (_, size) => a.to_le_bytes()[..usize::from(size).min(8)].to_vec(),
                };
                put(case, linear(case, &m), &bytes);
            }
            return;
        }
        Op::Lds | Op::Les | Op::Lfs | Op::Lgs | Op::Lss => {
            if let Some(m) = insn.mem() {
                let mut pointer = values::number(rng).to_le_bytes()[..usize::from(m.size).saturating_sub(2).min(8)].to_vec();
                pointer.extend(data_selector(rng).to_le_bytes());
                put(case, linear(case, &m), &pointer);
            }
            return;
        }
        Op::Fxrstor | Op::Fxrstor64 => {
            if let Some(m) = insn.mem() {
                let mut other = Case::new(case.mode, false);
                floats(&mut other, rng);
                put(case, linear(case, &m), &other.fpu.0);
            }
            return;
        }
        Op::Ldmxcsr if rng.chance(80) => {
            if let Some(m) = insn.mem() {
                put(case, linear(case, &m), &(rng.u64() as u32 & 0xffff).to_le_bytes());
            }
            return;
        }
        _ => {}
    }
    if which == Group::Segment || insn.op() == Op::Lldt || insn.op() == Op::Ltr {
        // A selector in the source.
        let value = data_selector(rng);
        match insn.operands().last() {
            Some(Operand::Reg(r)) if r.is_gpr() && !chosen.has(r.full_register().number()) => {
                set(case, r.full_register().number(), 2, value.into());
            }
            Some(Operand::Mem(m)) => put(case, linear(case, &m), &value.to_le_bytes()),
            _ => {}
        }
        return;
    }
    // What memory holds: mostly what the pages do.
    if rng.chance(45) {
        for operand in insn.operands() {
            let Operand::Mem(m) = operand else { continue };
            let at = linear(case, &m);
            let bytes = match (which, m.size) {
                (Group::X87, 10) => values::extended(rng).to_vec(),
                (Group::X87, 4) | (Group::Sse, 4) => values::single(rng).to_le_bytes().to_vec(),
                (Group::X87, 8) => values::double(rng).to_le_bytes().to_vec(),
                (Group::Sse | Group::Mmx, size) => values::vector(rng)[..usize::from(size).min(16)].to_vec(),
                (_, size) => values::number(rng).to_le_bytes()[..usize::from(size).min(8)].to_vec(),
            };
            put(case, at, &bytes);
        }
    }
}

/// Values a system instruction accepts, or nearly: random ones are nearly always refused.
fn system_operands(case: &mut Case, insn: &Insn, rng: &mut Rng) -> bool {
    use emu_x86cpu::{cr0, cr4, efer, rflags};
    let kernel = [0x1180, 0xffff_8000_0000_1000, 0x7fff_ffff_ffff, 1 << 47, u64::MAX];
    if insn.op() == Op::Wrmsr {
        let value = match case.gpr[1] as u32 {
            0xc000_0080 => crate::case::msrs().efer ^ rng.pick(&[0, efer::SCE, efer::NXE, efer::LME, efer::LMA, 1 << 1, 1 << 14]),
            0xc000_0081 => u64::from(code_selector(case, rng)) << 32 | u64::from(code_selector(case, rng)) << 48,
            0xc000_0084 => rng.u64() & rflags::DEFINED,
            0x174 => code_selector(case, rng).into(),
            0x277 => rng.u64() & 0x0707_0707_0707_0707 ^ rng.pick(&[0, 0, 0, 2, 8 << 32]),
            _ => rng.pick(&kernel),
        };
        (case.gpr[0], case.gpr[2]) = (value & 0xffff_ffff, value >> 32);
        return true;
    }
    if let (Some(Operand::Reg(to)), Some(Operand::Reg(from))) = (insn.operand(0), insn.operand(1)) {
        let value = if to == Reg::CR0 {
            crate::case::CR0
                ^ rng.pick(&[0, cr0::MP, cr0::EM, cr0::TS, cr0::ET, cr0::NE, cr0::WP, cr0::AM, cr0::PG, cr0::PE, 1 << 30, 3 << 29, 1 << 32])
        } else if to == Reg::CR3 {
            layout::cr3(layout::slot(0)) ^ rng.pick(&[0, 0x18, 7, 1 << 63, 1 << 52])
        } else if to == Reg::CR4 {
            crate::case::CR4
                ^ rng.pick(&[
                    0,
                    1,
                    2,
                    4,
                    8,
                    0x10,
                    0x20,
                    0x40,
                    0x80,
                    0x100,
                    cr4::SMEP,
                    cr4::SMAP,
                    cr4::PCIDE,
                    cr4::FSGSBASE,
                    1 << 11,
                    1 << 23,
                ])
        } else if to == Reg::DR6 || to == Reg::DR7 {
            // A breakpoint on an instruction or an access, by one register or more, but not general detect.
            rng.u64() & 0xffff_dfff
        } else if to.is_dr() {
            rng.pick(&[case.at, 0x1000, 0x4000, 0x4800, 1 << 47])
        } else {
            return false;
        };
        case.gpr[from.full_register().number()] = value;
        return true;
    }
    if matches!(insn.op(), Op::Lidt | Op::Lgdt)
        && let Some(m) = insn.mem()
    {
        let mut table = if insn.op() == Op::Lidt { layout::idtr() } else { layout::gdtr() };
        table.limit = table.limit.wrapping_add(rng.pick(&[0, 0, 0x100, 0u16.wrapping_sub(0x10), 0u16.wrapping_sub(1)]));
        let bytes = [&table.limit.to_le_bytes()[..], &table.base.to_le_bytes()].concat();
        put(case, linear(case, &m), &bytes);
        return true;
    }
    if insn.op() == Op::Invpcid
        && let (Some(Operand::Reg(kind)), Some(m)) = (insn.operand(0), insn.mem())
    {
        case.gpr[kind.full_register().number()] = rng.below(5);
        let bytes = [rng.pick(&[0u64, 1, 0x1000]).to_le_bytes(), rng.pick(&kernel).to_le_bytes()].concat();
        put(case, linear(case, &m), &bytes);
        return true;
    }
    if matches!(insn.op(), Op::Sysret | Op::Sysretq | Op::Sysexit | Op::Sysexitq) {
        case.gpr[1] = code_target(case, rng);
        case.gpr[2] = code_target(case, rng);
        case.gpr[11] = rng.u64() & !rflags::TF;
        return true;
    }
    false
}

/// Points the relative branch at `start` outside the case's own code, so that no case loops.
fn aim(case: &mut Case, start: usize, len: usize, rng: &mut Rng) {
    let next = case.at + (start + len) as u64;
    let bytes = &case.code[start..start + len];
    // The displacement is the last bytes: 1 for the short forms, else what the operand size says.
    let Some(insn) = decode_alike(case.mode, bytes, case.at + start as u64) else { return };
    let form = format!("{:?}", insn.form());
    let width = if form.contains("rel8") {
        1
    } else if form.contains("rel16") {
        2
    } else {
        4
    };
    let after = case.end() - next;
    let displacement = if width == 1 {
        // Past the end, or before the start.
        let back = next - case.at;
        if after < 120 && (rng.chance(60) || back > 120) {
            after + rng.below(127 - after)
        } else {
            (back + 1 + rng.below(127 - back.min(126))).wrapping_neg()
        }
    } else {
        code_target(case, rng).wrapping_sub(next)
    };
    // Too far for a byte only when the code is longer than one reaches; it then lands in the code.
    let end = start + len;
    case.code[end - width..end].copy_from_slice(&displacement.to_le_bytes()[..width]);
}

#[cfg(test)]
mod tests {
    use super::*;

    const MODES: [Mode; 3] = [Mode::Bits16, Mode::Bits32, Mode::Bits64];

    #[test]
    fn every_form_gets_cases_and_a_seed_repeats_them() {
        for mode in MODES {
            let generator = Generator::new(mode, &[Group::Integer]);
            for &form in forms::forms(mode).keys() {
                let encodings = &forms::forms(mode)[&form];
                if sample(mode, &encodings[0]).is_some_and(|i| no_answer(&i).is_some()) {
                    continue;
                }
                let made: Vec<Case> = (0..8).filter_map(|seed| generator.case(form, seed)).collect();
                assert!(made.len() >= 6, "{mode:?} {form:?}: {} of 8", made.len());
                assert_eq!(made[0].to_string().parse(), Ok(made[0].clone()));
                for (seed, case) in (0..8).filter_map(|seed| generator.case(form, seed)).enumerate() {
                    assert_eq!(case, made[seed]);
                    let insns = case.instructions();
                    assert!(insns.iter().any(|i| i.form() == form), "{mode:?} {form:?} not in {case}");
                    assert!((1..=MAX_INSTRUCTIONS).contains(&insns.len()));
                    assert!(!undefined::is_used(&insns));
                }
            }
        }
    }

    /// Where the first instruction's operand is, over many seeds.
    #[test]
    fn operands_land_in_every_kind_of_memory() {
        let generator = Generator::new(Mode::Bits64, &[Group::Integer]);
        let mut seen = std::collections::BTreeMap::new();
        const N: u64 = 4000;
        for seed in 0..N {
            let case = generator.case(Form::Add_r64_rm64, seed).expect("a case");
            let insn = case.instructions()[0];
            let Some(m) = insn.mem() else { continue };
            let at = linear(&case, &m);
            let kind = |a: u64| layout::Page::at(a).map(|(n, _)| n);
            let what = match (kind(at), kind(at.wrapping_add(7))) {
                (Some(a), Some(b)) if a == b => ["code", "code", "data", "data", "read-only", "supervisor", "data", "data"][a],
                (Some(_), Some(_)) => "across",
                (Some(_), None) => "off the end",
                (None, Some(_)) => "into the start",
                (None, None) if !emu_x86walk::is_canonical(at, false) => "not canonical",
                _ => "unmapped",
            };
            *seen.entry(what).or_insert(0) += 1;
        }
        for (what, least) in [
            ("data", 600),
            ("across", 100),
            ("read-only", 20),
            ("supervisor", 20),
            ("off the end", 40),
            ("into the start", 15),
            ("not canonical", 10),
            ("unmapped", 20),
            ("code", 10),
        ] {
            assert!(seen.get(what).copied().unwrap_or(0) >= least, "{what}: {seen:?}");
        }
    }
}
