//! An [`Insn`] as `llvm-objdump -M no-aliases` writes it, so the two can be compared word by word:
//! that holds every operand to LLVM's reading, not the operation's name alone.

use simee_emu_a64dec::{Addr, Args, Cond, Extend, Insn, Op, Reg, Shift, Size};

const CONDS: [&str; 16] = ["eq", "ne", "hs", "lo", "mi", "pl", "vs", "vc", "hi", "ls", "ge", "lt", "gt", "le", "al", "nv"];

fn cond(c: Cond) -> &'static str {
    CONDS[usize::from(c.0 & 15)]
}

fn r(sf: bool, reg: Reg) -> String {
    let w = if sf { 'x' } else { 'w' };
    match reg.index() {
        31 => format!("{w}zr"),
        32 if sf => "sp".into(),
        32 => "wsp".into(),
        n => format!("{w}{n}"),
    }
}

fn letter(size: Size) -> char {
    ['b', 'h', 's', 'd', 'q'][size.log2() as usize]
}

/// A scalar register.
fn s(size: Size, n: u8) -> String {
    format!("{}{n}", letter(size))
}

/// A vector register of 64 or 128 bits.
fn v(size: Size, q: bool, n: u8) -> String {
    format!("v{n}.{}{}", (if q { 16 } else { 8 }) / size.bytes(), letter(size))
}

/// A scalar or vector register, as the instruction is.
fn x(scalar: bool, size: Size, q: bool, n: u8) -> String {
    if scalar { s(size, n) } else { v(size, q, n) }
}

fn wider(size: Size) -> Size {
    Size::from_log2(size.log2() + 1)
}

fn hex(value: i64) -> String {
    if value < 0 { format!("#-{:#x}", value.unsigned_abs()) } else { format!("#{value:#x}") }
}

fn address(addr: Addr, pc: u64) -> String {
    match addr {
        Addr::Offset { rn, imm: 0 } => format!("[{}]", r(true, rn)),
        Addr::Offset { rn, imm } => format!("[{}, {}]", r(true, rn), hex(imm)),
        Addr::Pre { rn, imm } => format!("[{}, {}]!", r(true, rn), hex(imm)),
        Addr::Post { rn, imm } => format!("[{}], {}", r(true, rn), hex(imm)),
        Addr::PostReg { rn, rm } => format!("[{}], {}", r(true, rn), r(true, rm)),
        Addr::Index { rn, rm, extend, amount, scaled } => {
            let wide = matches!(extend, Extend::Uxtx | Extend::Sxtx);
            let name = match extend {
                Extend::Uxtx => "lsl".to_string(),
                e => format!("{e:?}").to_lowercase(),
            };
            let tail = match (scaled, extend) {
                (true, _) => format!(", {name} #{amount}"),
                (false, Extend::Uxtx) => String::new(),
                (false, _) => format!(", {name}"),
            };
            format!("[{}, {}{tail}]", r(true, rn), r(wide, rm))
        }
        Addr::Literal { offset } => format!("{:#x}", pc.wrapping_add_signed(offset)),
    }
}

fn barrier(crm: u32) -> String {
    let name = ["", "oshld", "oshst", "osh", "", "nshld", "nshst", "nsh", "", "ishld", "ishst", "ish", "", "ld", "st", "sy"];
    match name.get(crm as usize) {
        Some(n) if !n.is_empty() => (*n).to_string(),
        _ => format!("#{crm:#x}"),
    }
}

fn prefetch(op: u8) -> String {
    let (kind, level, stream) = (op >> 3, (op >> 1) & 3, op & 1);
    if kind == 3 {
        return format!("#{op:#04x}");
    }
    let level = ["l1", "l2", "l3", "slc"][usize::from(level)];
    format!("{}{level}{}", ["pld", "pli", "pst"][usize::from(kind)], ["keep", "strm"][usize::from(stream)])
}

/// The operations whose result or sources are of twice the element size.
enum Width {
    Same,
    Long,
    Wide,
    Narrow,
}

fn width(op: Op) -> Width {
    use Op::*;
    match op {
        Saddl | Uaddl | Ssubl | Usubl | Sabal | Uabal | Sabdl | Uabdl | Smlal | Umlal | Smlsl | Umlsl | Smull | Umull | Sqdmlal
        | Sqdmlsl | Sqdmull | Pmull | Sshll | Ushll | Shll | Fcvtl => Width::Long,
        Saddw | Uaddw | Ssubw | Usubw => Width::Wide,
        Addhn | Raddhn | Subhn | Rsubhn | Xtn | Sqxtn | Uqxtn | Sqxtun | Fcvtn | Fcvtxn | Bfcvtn | Shrn | Rshrn | Sqshrn | Uqshrn
        | Sqrshrn | Uqrshrn | Sqshrun | Sqrshrun => Width::Narrow,
        _ => Width::Same,
    }
}

/// The destination and sources of a vector operation, without the immediate.
fn vector(op: Op, size: Size, q: bool, scalar: bool, [rd, rn, rm, ra]: [u8; 4], sources: usize) -> String {
    use Op::*;
    let regs = |list: Vec<String>| list.into_iter().take(sources + 1).collect::<Vec<_>>().join(", ");
    let same = |size| regs(vec![x(scalar, size, q, rd), x(scalar, size, q, rn), x(scalar, size, q, rm), x(scalar, size, q, ra)]);
    match op {
        Sha1c | Sha1p | Sha1m => format!("q{rd}, s{rn}, v{rm}.4s"),
        Sha1h => format!("s{rd}, s{rn}"),
        Sha1su0 | Sha256su1 | Sm3partw1 | Sm3partw2 | Sm4ekey => format!("v{rd}.4s, v{rn}.4s, v{rm}.4s"),
        Sm3ss1 => format!("v{rd}.4s, v{rn}.4s, v{rm}.4s, v{ra}.4s"),
        Sha1su1 | Sha256su0 | Sm4e => format!("v{rd}.4s, v{rn}.4s"),
        Sha256h | Sha256h2 => format!("q{rd}, q{rn}, v{rm}.4s"),
        Sha512h | Sha512h2 => format!("q{rd}, q{rn}, v{rm}.2d"),
        Sha512su0 => format!("v{rd}.2d, v{rn}.2d"),
        Saddlp | Uaddlp | Sadalp | Uadalp => format!("{}, {}", v(wider(size), q, rd), v(size, q, rn)),
        Saddlv | Uaddlv => format!("{}, {}", s(wider(size), rd), v(size, q, rn)),
        Smaxv | Umaxv | Sminv | Uminv | Addv | Fmaxv | Fminv | Fmaxnmv | Fminnmv => format!("{}, {}", s(size, rd), v(size, q, rn)),
        Addp | Faddp | Fmaxp | Fminp | Fmaxnmp | Fminnmp if scalar => {
            format!("{}, v{rn}.2{}", s(size, rd), letter(size))
        }
        Sdot | Udot | Usdot | Sudot => format!("{}, {}, {}", v(Size::S, q, rd), v(Size::B, q, rn), v(Size::B, q, rm)),
        Bfdot => format!("{}, {}, {}", v(Size::S, q, rd), v(Size::H, q, rn), v(Size::H, q, rm)),
        Smmla | Ummla | Usmmla => format!("v{rd}.4s, v{rn}.16b, v{rm}.16b"),
        Bfmmla | Bfmlalb | Bfmlalt => format!("v{rd}.4s, v{rn}.8h, v{rm}.8h"),
        Fmlal | Fmlsl | Fmlal2 | Fmlsl2 => format!("{}, v{rn}.{n}h, v{rm}.{n}h", v(Size::S, q, rd), n = if q { 4 } else { 2 }),
        _ => {
            let d = |n| x(scalar, wider(size), true, n);
            let narrow = |n| x(scalar, size, q, n);
            let quad = |n: u8| format!("v{n}.1q");
            match width(op) {
                Width::Same => same(size),
                Width::Long if op == Pmull && size == Size::D => regs(vec![quad(rd), narrow(rn), narrow(rm)]),
                Width::Long => regs(vec![d(rd), narrow(rn), narrow(rm)]),
                Width::Wide => regs(vec![d(rd), d(rn), narrow(rm)]),
                Width::Narrow => regs(vec![narrow(rd), d(rn), d(rm)]),
            }
        }
    }
}

/// How many source registers a [`Args::Vec`] operation names.
fn sources(op: Op) -> usize {
    use Op::*;
    match op {
        Rev64 | Rev32 | Rev16 | Saddlp | Uaddlp | Sadalp | Uadalp | Suqadd | Usqadd | Cls | Clz | Cnt | Not | Rbit | Sqabs | Sqneg
        | Abs | Neg | Xtn | Sqxtn | Uqxtn | Sqxtun | Fcvtn | Fcvtxn | Bfcvtn | Fcvtl | Shll | Fabs | Fneg | Fsqrt | Frintn | Frinta
        | Frintp | Frintm | Frintx | Frintz | Frinti | Fcvtns | Fcvtnu | Fcvtps | Fcvtpu | Fcvtms | Fcvtmu | Fcvtzs | Fcvtzu | Fcvtas
        | Fcvtau | Scvtf | Ucvtf | Urecpe | Ursqrte | Frecpe | Frsqrte | Frecpx | Frint32z | Frint32x | Frint64z | Frint64x | Aese
        | Aesd | Aesmc | Aesimc | Saddlv | Uaddlv | Smaxv | Umaxv | Sminv | Uminv | Addv | Fmaxv | Fminv | Fmaxnmv | Fminnmv | Sha1h
        | Sha1su1 | Sha256su0 | Sha512su0 | Sm4e => 1,
        Eor3 | Bcax | Sm3ss1 => 3,
        _ => 2,
    }
}

/// The name, with the `2` of an upper half and the size a load or an atomic spells.
pub fn name(insn: &Insn) -> String {
    use Op::*;
    let lower = insn.op.name().to_lowercase();
    let suffix = |size: Size, sf: bool| match size {
        Size::B => "b",
        Size::H => "h",
        Size::S if sf => "w",
        _ => "",
    };
    match (insn.op, insn.args) {
        (Ldr | Str | Ldur | Stur | Ldtr | Sttr | Ldapur | Stlur, Args::Mem { size, vector: false, .. }) => {
            format!("{lower}{}", if size == Size::B || size == Size::H { suffix(size, false) } else { "" })
        }
        (Ldrs | Ldurs | Ldtrs | Ldapurs, Args::Mem { size, .. }) => format!("{lower}{}", suffix(size, true)),
        (Stxr | Stlxr | Ldxr | Ldaxr | Stllr | Stlr | Ldlar | Ldar, Args::Exclusive { size, .. }) => {
            format!("{lower}{}", suffix(size, false))
        }
        (_, Args::Atomic { size, acquire, release, .. }) if insn.op != Casp => {
            let order = format!("{}{}", if acquire { "a" } else { "" }, if release { "l" } else { "" });
            let order = if insn.op == Ldapr { String::new() } else { order };
            format!("{lower}{order}{}", suffix(size, false))
        }
        (_, Args::Atomic { acquire, release, .. }) => {
            format!("{lower}{}{}", if acquire { "a" } else { "" }, if release { "l" } else { "" })
        }
        (Bcond, Args::CondBranch { cond: c, .. }) => format!("b.{}", cond(c)),
        (MsrImm, _) => "msr".into(),
        (Lslv | Lsrv | Asrv | Rorv, _) => lower.trim_end_matches('v').into(),
        (FmovToGeneral | FmovFromGeneral, _) => "fmov".into(),
        (DupScalar, _) => "mov".into(),
        (DupGeneral, _) => "dup".into(),
        (InsGeneral | InsElement, _) => "ins".into(),
        (_, Args::Vec { q: true, scalar: false, size, .. } | Args::VecImm { q: true, scalar: false, size, .. })
            if !matches!(width(insn.op), Width::Same | Width::Wide) || matches!(width(insn.op), Width::Wide) =>
        {
            let _ = size;
            format!("{lower}2")
        }
        (_, Args::VecElem { q: true, scalar: false, .. }) if matches!(width(insn.op), Width::Long) => format!("{lower}2"),
        _ => lower,
    }
}

pub fn text(insn: &Insn, pc: u64) -> String {
    let operands = operands(insn, pc);
    if operands.is_empty() { name(insn) } else { format!("{} {operands}", name(insn)) }
}

fn operands(insn: &Insn, pc: u64) -> String {
    use Op::*;
    let op = insn.op;
    let target = |offset: i64| format!("{:#x}", pc.wrapping_add_signed(offset));
    match insn.args {
        Args::None => String::new(),
        Args::Imm { imm } => match op {
            Udf => format!("#{imm:#x}"),
            Clrex => format!("#{imm:#x}"),
            Isb if imm == 15 => "sy".into(),
            Isb => format!("#{imm:#x}"),
            Dsb | Dmb => barrier(imm),
            Bti => ["", "c", "j", "jc"][((imm >> 1) & 3) as usize].into(),
            _ => format!("#{imm:#x}"),
        },
        Args::Adr { rd, offset } => {
            let base = if op == Adrp { pc & !0xfff } else { pc };
            format!("{}, {:#x}", r(true, rd), base.wrapping_add_signed(offset))
        }
        Args::Imm2 { sf, rd, rn, imm } => {
            if matches!(op, Add | Adds | Sub | Subs) {
                let (imm, shifted) = if imm > 0xfff { (imm >> 12, ", lsl #12") } else { (imm, "") };
                format!("{}, {}, #{imm:#x}{shifted}", r(sf, rd), r(sf, rn))
            } else {
                format!("{}, {}, #{imm:#x}", r(sf, rd), r(sf, rn))
            }
        }
        Args::MovWide { sf, rd, imm, shift: 0 } => format!("{}, #{imm:#x}", r(sf, rd)),
        Args::MovWide { sf, rd, imm, shift } => format!("{}, #{imm:#x}, lsl #{shift}", r(sf, rd)),
        Args::Bitfield { sf, rd, rn, immr, imms } => format!("{}, {}, #{immr:#x}, #{imms:#x}", r(sf, rd), r(sf, rn)),
        Args::Extr { sf, rd, rn, rm, lsb } => format!("{}, {}, {}, #{lsb:#x}", r(sf, rd), r(sf, rn), r(sf, rm)),
        Args::Shifted { sf, rd, rn, rm, shift, amount } => {
            let tail = if shift == Shift::Lsl && amount == 0 {
                String::new()
            } else {
                format!(", {} #{amount}", format!("{shift:?}").to_lowercase())
            };
            format!("{}, {}, {}{tail}", r(sf, rd), r(sf, rn), r(sf, rm))
        }
        Args::Extended { sf, rd, rn, rm, extend, amount } => {
            let wide = sf && matches!(extend, Extend::Uxtx | Extend::Sxtx);
            let plain = if sf { Extend::Uxtx } else { Extend::Uxtw };
            let tail = if (rd == Reg::SP || rn == Reg::SP) && extend == plain {
                if amount == 0 { String::new() } else { format!(", lsl #{amount}") }
            } else {
                let name = format!("{extend:?}").to_lowercase();
                if amount == 0 { format!(", {name}") } else { format!(", {name} #{amount}") }
            };
            format!("{}, {}, {}{tail}", r(sf, rd), r(sf, rn), r(wide, rm))
        }
        Args::Regs { sf, rd, rn, rm, ra } => match op {
            Madd | Msub => format!("{}, {}, {}, {}", r(sf, rd), r(sf, rn), r(sf, rm), r(sf, ra)),
            Smaddl | Smsubl | Umaddl | Umsubl => format!("{}, {}, {}, {}", r(true, rd), r(false, rn), r(false, rm), r(true, ra)),
            Rbit | Rev16 | Rev | Rev32 | Clz | Cls => format!("{}, {}", r(sf, rd), r(sf, rn)),
            Pacia | Pacib | Pacda | Pacdb | Autia | Autib | Autda | Autdb => format!("{}, {}", r(true, rd), r(true, rn)),
            Paciza | Pacizb | Pacdza | Pacdzb | Autiza | Autizb | Autdza | Autdzb | Xpaci | Xpacd => r(true, rd),
            Setf8 | Setf16 => r(false, rn),
            Crc32b | Crc32h | Crc32w | Crc32x | Crc32cb | Crc32ch | Crc32cw | Crc32cx => {
                format!("{}, {}, {}", r(false, rd), r(false, rn), r(sf, rm))
            }
            _ => format!("{}, {}, {}", r(sf, rd), r(sf, rn), r(sf, rm)),
        },
        Args::CondSelect { sf, rd, rn, rm, cond: c } => format!("{}, {}, {}, {}", r(sf, rd), r(sf, rn), r(sf, rm), cond(c)),
        Args::CondCompare { sf, rn, rm, nzcv, cond: c } => format!("{}, {}, #{nzcv:#x}, {}", r(sf, rn), r(sf, rm), cond(c)),
        Args::CondCompareImm { sf, rn, imm, nzcv, cond: c } => format!("{}, #{imm:#x}, #{nzcv:#x}, {}", r(sf, rn), cond(c)),
        Args::FlagInsert { rn, rotate, mask } => format!("{}, #{rotate:#x}, #{mask:#x}", r(true, rn)),
        Args::Branch { offset } | Args::CondBranch { offset, .. } => target(offset),
        Args::CompareBranch { sf, rt, offset } => format!("{}, {}", r(sf, rt), target(offset)),
        Args::TestBranch { rt, bit, offset } => format!("{}, #{bit:#x}, {}", r(bit >= 32, rt), target(offset)),
        Args::BranchReg { rn, rm } => match op {
            Retaa | Retab | Eret | Eretaa | Eretab | Drps => String::new(),
            Ret if rn.index() == 30 => String::new(),
            Braa | Brab | Blraa | Blrab => format!("{}, {}", r(true, rn), r(true, rm)),
            _ => r(true, rn),
        },
        Args::SysReg { rt, .. } => r(true, rt),
        Args::Sys { .. } | Args::PState { .. } => String::new(),
        Args::Mem { size, sf, vector, rt, addr } => {
            let rt = if vector { s(size, rt) } else { r(sf, Reg::zr(rt.into())) };
            format!("{rt}, {}", address(addr, pc))
        }
        Args::Pair { size, sf, vector, rt, rt2, addr } => {
            let reg = |n: u8| if vector { s(size, n) } else { r(sf, Reg::zr(n.into())) };
            format!("{}, {}, {}", reg(rt), reg(rt2), address(addr, pc))
        }
        Args::Prefetch { prfop, addr } => format!("{}, {}", prefetch(prfop), address(addr, pc)),
        Args::Exclusive { size, rs, rt, rt2, rn } => {
            let sf = size == Size::D;
            let at = format!("[{}]", r(true, rn));
            match op {
                Stxr | Stlxr => format!("{}, {}, {at}", r(false, rs), r(sf, rt)),
                Stxp | Stlxp => format!("{}, {}, {}, {at}", r(false, rs), r(sf, rt), r(sf, rt2)),
                Ldxp | Ldaxp => format!("{}, {}, {at}", r(sf, rt), r(sf, rt2)),
                _ => format!("{}, {at}", r(sf, rt)),
            }
        }
        Args::Atomic { size, rs, rt, rn, .. } => {
            let sf = size == Size::D;
            let at = format!("[{}]", r(true, rn));
            let next = |reg: Reg| Reg::zr(reg.index() as u32 + 1);
            match op {
                Casp => format!("{}, {}, {}, {}, {at}", r(sf, rs), r(sf, next(rs)), r(sf, rt), r(sf, next(rt))),
                Ldapr => format!("{}, {at}", r(sf, rt)),
                _ => format!("{}, {}, {at}", r(sf, rs), r(sf, rt)),
            }
        }
        Args::Structure { size, q, rt, count, lane, addr } => {
            let regs: Vec<String> = (0..count)
                .map(|i| {
                    let n = (rt + i) % 32;
                    match lane {
                        Some(_) => format!("v{n}.{}", letter(size)),
                        None => v(size, q, n),
                    }
                })
                .collect();
            let lane = lane.map_or(String::new(), |l| format!("[{l}]"));
            let addr = match addr {
                Addr::Post { rn, imm } => format!("[{}], #{imm}", r(true, rn)),
                other => address(other, pc),
            };
            format!("{{ {} }}{lane}, {addr}", regs.join(", "))
        }
        Args::Fp { size, rd, rn, rm, ra } => {
            let count = match op {
                Fmadd | Fmsub | Fnmadd | Fnmsub => 4,
                Fmov | Fabs | Fneg | Fsqrt | Frintn | Frintp | Frintm | Frintz | Frinta | Frintx | Frinti | Frint32z | Frint32x
                | Frint64z | Frint64x => 2,
                _ => 3,
            };
            [rd, rn, rm, ra][..count].iter().map(|&n| s(size, n)).collect::<Vec<_>>().join(", ")
        }
        Args::FpCompare { size, rn, rm, zero } => {
            if zero {
                format!("{}, #0.0", s(size, rn))
            } else {
                format!("{}, {}", s(size, rn), s(size, rm))
            }
        }
        Args::FpCondCompare { size, rn, rm, nzcv, cond: c } => format!("{}, {}, #{nzcv:#x}, {}", s(size, rn), s(size, rm), cond(c)),
        Args::FpSelect { size, rd, rn, rm, cond: c } => format!("{}, {}, {}, {}", s(size, rd), s(size, rn), s(size, rm), cond(c)),
        Args::FpConvert { from, to, rd, rn } => format!("{}, {}", s(to, rd), s(from, rn)),
        Args::FpImm { size, rd, bits } => format!("{}, #{:.8}", s(size, rd), float(size, bits)),
        Args::FpInt { sf, size, rd, rn, fbits, top } => {
            let g = |n: u8| r(sf, Reg::zr(n.into()));
            let tail = if fbits == 0 { String::new() } else { format!(", #{fbits}") };
            let float = |n: u8| if top { format!("v{n}.d[1]") } else { s(size, n) };
            match op {
                Scvtf | Ucvtf | FmovFromGeneral => format!("{}, {}{tail}", float(rd), g(rn)),
                _ => format!("{}, {}{tail}", g(rd), float(rn)),
            }
        }
        Args::Lane { size, q, sf, rd, rn, index, index2 } => {
            let c = letter(size);
            match op {
                DupScalar => format!("{}, v{rn}.{c}[{index}]", s(size, rd)),
                Dup => format!("{}, v{rn}.{c}[{index}]", v(size, q, rd)),
                DupGeneral => format!("{}, {}", v(size, q, rd), r(sf, Reg::zr(rn.into()))),
                InsGeneral => format!("v{rd}.{c}[{index}], {}", r(sf, Reg::zr(rn.into()))),
                InsElement => format!("v{rd}.{c}[{index}], v{rn}.{c}[{index2}]"),
                _ => format!("{}, v{rn}.{c}[{index}]", r(sf, Reg::zr(rd.into()))),
            }
        }
        Args::Vec { size, q, scalar, rd, rn, rm, ra } => {
            let regs = vector(op, size, q, scalar, [rd, rn, rm, ra], sources(op));
            if op == Shll { format!("{regs}, #{}", 8 << size.log2()) } else { regs }
        }
        Args::VecImm { size, q, scalar, rd, rn, rm, imm } => match op {
            Movi | Mvni | Orr | Bic => {
                if size == Size::D {
                    format!("{}, #{imm:#018x}", if q { v(size, q, rd) } else { s(size, rd) })
                } else if size == Size::S && imm & 0xff == 0xff && imm > 0xff && matches!(op, Movi | Mvni) {
                    let by = if imm & 0xffff == 0xffff { 16 } else { 8 };
                    format!("{}, #{:#x}, msl #{by}", v(size, q, rd), imm >> by)
                } else if imm > 0xff {
                    let by = (imm.trailing_zeros() / 8) * 8;
                    format!("{}, #{:#x}, lsl #{by}", v(size, q, rd), imm >> by)
                } else {
                    format!("{}, #{imm:#x}", v(size, q, rd))
                }
            }
            Fmov => format!("{}, #{:.8}", v(size, q, rd), float(size, imm)),
            Ext => format!("{}, {}, {}, #{imm:#x}", v(size, q, rd), v(size, q, rn), v(size, q, rm)),
            Tbl | Tbx => {
                let table: Vec<String> = (0..imm as u8).map(|i| format!("v{}.16b", (rn + i) % 32)).collect();
                format!("{}, {{ {} }}, {}", v(size, q, rd), table.join(", "), v(size, q, rm))
            }
            Xar => format!("v{rd}.2d, v{rn}.2d, v{rm}.2d, #{imm}"),
            Sm3tt1a | Sm3tt1b | Sm3tt2a | Sm3tt2b => format!("v{rd}.4s, v{rn}.4s, v{rm}.s[{imm}]"),
            Fcmla | Fcadd => format!("{}, {}, {}, #{imm}", v(size, q, rd), v(size, q, rn), v(size, q, rm)),
            Cmgt | Cmge | Cmeq | Cmle | Cmlt => format!("{}, #{imm}", vector(op, size, q, scalar, [rd, rn, 0, 0], 1)),
            Fcmgt | Fcmge | Fcmeq | Fcmle | Fcmlt => format!("{}, #0.0", vector(op, size, q, scalar, [rd, rn, 0, 0], 1)),
            _ => format!("{}, #{imm:#x}", vector(op, size, q, scalar, [rd, rn, 0, 0], 1)),
        },
        Args::VecElem { size, q, scalar, rd, rn, rm, index, rotate } => {
            let element = format!("v{rm}.{}[{index}]", letter(size));
            let first = match op {
                Sdot | Udot | Usdot | Sudot => format!("{}, {}", v(Size::S, q, rd), v(Size::B, q, rn)),
                Bfdot => format!("{}, {}", v(Size::S, q, rd), v(Size::H, q, rn)),
                Bfmlalb | Bfmlalt => format!("v{rd}.4s, v{rn}.8h"),
                Fmlal | Fmlsl | Fmlal2 | Fmlsl2 => format!("{}, v{rn}.{}h", v(Size::S, q, rd), if q { 4 } else { 2 }),
                _ if matches!(width(op), Width::Long) => format!("{}, {}", x(scalar, wider(size), true, rd), x(scalar, size, q, rn)),
                _ => format!("{}, {}", x(scalar, size, q, rd), x(scalar, size, q, rn)),
            };
            let element = match op {
                Sdot | Udot | Usdot | Sudot => format!("v{rm}.4b[{index}]"),
                Bfdot => format!("v{rm}.2h[{index}]"),
                _ => element,
            };
            if op == Fcmla { format!("{first}, {element}, #{rotate}") } else { format!("{first}, {element}") }
        }
    }
}

fn float(size: Size, bits: u64) -> f64 {
    match size {
        Size::H => {
            let (sign, e, f) = (bits >> 15, (bits >> 10) & 31, bits & 0x3ff);
            let value = (1.0 + f as f64 / 1024.0) * 2f64.powi(e as i32 - 15);
            if sign == 1 { -value } else { value }
        }
        Size::S => f64::from(f32::from_bits(bits as u32)),
        _ => f64::from_bits(bits),
    }
}

/// Numbers in decimal, and nothing for an offset of 0: the two listings differ in both.
fn normal(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(at) = rest.find('#') {
        out.push_str(&rest[..=at]);
        rest = &rest[at + 1..];
        let end = rest.find([',', ']', ' ']).unwrap_or(rest.len());
        let (number, after) = rest.split_at(end);
        let (sign, digits) = number.strip_prefix('-').map_or((1, number), |d| (-1, d));
        let value = match digits.strip_prefix("0x") {
            Some(h) => i128::from_str_radix(h, 16).ok(),
            None => digits.parse().ok(),
        };
        match value {
            Some(v) => out.push_str(&(sign * v).to_string()),
            None => out.push_str(number),
        }
        rest = after;
    }
    out.push_str(rest);
    out.replace(", #0]", "]")
}

/// The alias LLVM writes even when asked for none, where our operation and operands name it.
fn alias(insn: &Insn) -> Option<String> {
    use Op::*;
    let signed = |sf: bool, value: u64| if sf { value as i64 } else { i64::from(value as u32 as i32) };
    Some(match (insn.op, insn.args) {
        (Movz | Movn, Args::MovWide { sf, rd, imm, shift }) => {
            let value = u64::from(imm) << shift;
            let value = if insn.op == Movn { !value } else { value };
            format!("mov {}, #{}", r(sf, rd), signed(sf, value))
        }
        (Orr, Args::Imm2 { sf, rd, rn: Reg::ZR, imm }) => format!("mov {}, #{}", r(sf, rd), signed(sf, imm)),
        (Sbfm | Ubfm | Bfm, Args::Bitfield { sf, rd, rn, immr, imms }) => {
            let width: u8 = if sf { 64 } else { 32 };
            let (d, n) = (r(sf, rd), r(sf, rn));
            let insert = (width - immr) % width;
            match insn.op {
                Ubfm if imms != width - 1 && imms + 1 == immr => format!("lsl {d}, {n}, #{}", width - 1 - imms),
                Ubfm if imms == width - 1 => format!("lsr {d}, {n}, #{immr}"),
                Sbfm if imms == width - 1 => format!("asr {d}, {n}, #{immr}"),
                Sbfm if immr == 0 && imms == 7 => format!("sxtb {d}, {}", r(false, rn)),
                Sbfm if immr == 0 && imms == 15 => format!("sxth {d}, {}", r(false, rn)),
                Sbfm if immr == 0 && imms == 31 && sf => format!("sxtw {d}, {}", r(false, rn)),
                Ubfm if immr == 0 && imms == 7 && !sf => format!("uxtb {d}, {n}"),
                Ubfm if immr == 0 && imms == 15 && !sf => format!("uxth {d}, {n}"),
                Bfm if imms < immr => format!("bfi {d}, {n}, #{insert}, #{}", imms + 1),
                Bfm => format!("bfxil {d}, {n}, #{immr}, #{}", imms - immr + 1),
                Ubfm if imms < immr => format!("ubfiz {d}, {n}, #{insert}, #{}", imms + 1),
                Ubfm => format!("ubfx {d}, {n}, #{immr}, #{}", imms - immr + 1),
                _ if imms < immr => format!("sbfiz {d}, {n}, #{insert}, #{}", imms + 1),
                _ => format!("sbfx {d}, {n}, #{immr}, #{}", imms - immr + 1),
            }
        }
        _ => return None,
    })
}

/// Whether one of LLVM's two lines, with and without aliases, says the same as we do. Where it has a
/// name for a number that we don't carry (system registers and operations), the names are not compared.
pub fn same(insn: &Insn, pc: u64, llvm: [&str; 2]) -> bool {
    use Op::*;
    let ours = normal(&alias(insn).unwrap_or_else(|| text(insn, pc)));
    llvm.iter().any(|llvm| {
        if ours == normal(llvm) {
            return true;
        }
        let (llvm_name, rest) = llvm.split_once(' ').unwrap_or((llvm, ""));
        match (insn.op, insn.args) {
            (Mrs, Args::SysReg { rt, .. }) => llvm_name == "mrs" && rest.starts_with(&format!("{},", r(true, rt))),
            (Msr, Args::SysReg { rt, .. }) => llvm_name == "msr" && rest.ends_with(&format!(", {}", r(true, rt))),
            (MsrImm, _) => llvm_name == "msr",
            (Sys | Sysl, _) => {
                matches!(llvm_name, "sys" | "sysl" | "dc" | "ic" | "at" | "tlbi" | "cfp" | "dvp" | "cpp" | "cosp")
                    || llvm_name.starts_with("gcs")
            }
            _ => false,
        }
    })
}
