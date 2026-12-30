//! Classic BPF for seccomp, built from rules: a rule is conditions that must all hold, and a system call that no rule
//! holds for gets the filter's default. Every comparison is of a whole 64-bit value, in two halves.

/// One instruction, `struct sock_filter`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct Insn {
    pub code: u16,
    pub jt: u8,
    pub jf: u8,
    pub k: u32,
}

pub const ALLOW: u32 = 0x7fff_0000;
pub const TRAP: u32 = 0x0003_0000;
pub const KILL_PROCESS: u32 = 0x8000_0000;
pub const ARCH_AARCH64: u32 = 0xc000_00b7;

const LOAD: u16 = 0x20; // BPF_LD | BPF_W | BPF_ABS
const JEQ: u16 = 0x15;
const JGT: u16 = 0x25;
const JGE: u16 = 0x35;
const RET: u16 = 0x06;

/// Offsets in `struct seccomp_data`.
const NR: u32 = 0;
const ARCH: u32 = 4;
const IP: u32 = 8;
const ARGS: u32 = 16;

/// A 64-bit value of the system call.
#[derive(Clone, Copy, Debug)]
pub enum Field {
    /// The address of the instruction after the `svc`.
    Ip,
    Arg(u32),
}

#[derive(Clone, Debug)]
pub enum Cond {
    Eq(Field, u64),
    AtMost(Field, u64),
    AtLeast(Field, u64),
    /// No bit outside the mask.
    Within3(Field),
}

pub struct Rule {
    pub nr: u32,
    pub when: Vec<Cond>,
}

/// A filter that allows what a rule holds for and answers everything else with `otherwise`. A call of another
/// architecture kills the process.
pub fn filter(rules: &[Rule], otherwise: u32) -> Vec<Insn> {
    let mut p = vec![insn(LOAD, ARCH, 0, 0), insn(JEQ, ARCH_AARCH64, 1, 0), insn(RET, KILL_PROCESS, 0, 0)];
    for rule in rules {
        // Instructions of this rule, with every jump that fails marked to go past its end.
        let mut b = vec![insn(LOAD, NR, 0, 0), insn(JEQ, rule.nr, 0, FAIL)];
        for c in &rule.when {
            cond(&mut b, c);
        }
        b.push(insn(RET, ALLOW, 0, 0));
        let end = b.len();
        for (i, x) in b.iter_mut().enumerate() {
            let past = u8::try_from(end - i - 1).unwrap_or(u8::MAX);
            if x.code != RET && x.code != LOAD {
                if x.jt == FAIL {
                    x.jt = past;
                }
                if x.jf == FAIL {
                    x.jf = past;
                }
            }
        }
        p.extend(b);
    }
    p.push(insn(RET, otherwise, 0, 0));
    p
}

const FAIL: u8 = 0xff;

fn insn(code: u16, k: u32, jt: u8, jf: u8) -> Insn {
    Insn { code, jt, jf, k }
}

/// The offsets of a field's low and high halves (little-endian).
fn halves(f: Field) -> (u32, u32) {
    let at = match f {
        Field::Ip => IP,
        Field::Arg(n) => ARGS + 8 * n,
    };
    (at, at + 4)
}

fn cond(b: &mut Vec<Insn>, c: &Cond) {
    match *c {
        Cond::Eq(f, v) => {
            let (lo, hi) = halves(f);
            b.extend([insn(LOAD, hi, 0, 0), insn(JEQ, (v >> 32) as u32, 0, FAIL)]);
            b.extend([insn(LOAD, lo, 0, 0), insn(JEQ, v as u32, 0, FAIL)]);
        }
        Cond::AtMost(f, v) => {
            let (lo, hi) = halves(f);
            // Above: fail. Equal: compare the low half. Below: skip those two.
            b.extend([
                insn(LOAD, hi, 0, 0),
                insn(JGT, (v >> 32) as u32, FAIL, 0),
                insn(JEQ, (v >> 32) as u32, 0, 2),
                insn(LOAD, lo, 0, 0),
                insn(JGT, v as u32, FAIL, 0),
            ]);
        }
        Cond::AtLeast(f, v) => {
            let (lo, hi) = halves(f);
            b.extend([
                insn(LOAD, hi, 0, 0),
                insn(JGT, (v >> 32) as u32, 3, 0),
                insn(JEQ, (v >> 32) as u32, 0, FAIL),
                insn(LOAD, lo, 0, 0),
                insn(JGE, v as u32, 0, FAIL),
            ]);
        }
        Cond::Within3(f) => {
            let (lo, hi) = halves(f);
            b.extend([insn(LOAD, hi, 0, 0), insn(JEQ, 0, 0, FAIL)]);
            b.extend([insn(LOAD, lo, 0, 0), insn(JGT, 7, FAIL, 0)]);
        }
    }
}

/// What the kernel would answer: the filter run over a call. `None` for a program that runs off its end or has an
/// instruction this builder doesn't make.
pub fn eval(p: &[Insn], nr: u32, arch: u32, ip: u64, args: [u64; 6]) -> Option<u32> {
    let mut data = [0u8; 64];
    data[0..4].copy_from_slice(&nr.to_le_bytes());
    data[4..8].copy_from_slice(&arch.to_le_bytes());
    data[8..16].copy_from_slice(&ip.to_le_bytes());
    for (i, a) in args.iter().enumerate() {
        data[16 + 8 * i..24 + 8 * i].copy_from_slice(&a.to_le_bytes());
    }
    let (mut pc, mut acc) = (0usize, 0u32);
    loop {
        let x = p.get(pc)?;
        pc += 1;
        let taken = match x.code {
            LOAD => {
                let at = x.k as usize;
                acc = u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?);
                continue;
            }
            RET => return Some(x.k),
            JEQ => acc == x.k,
            JGT => acc > x.k,
            JGE => acc >= x.k,
            _ => return None,
        };
        pc += usize::from(if taken { x.jt } else { x.jf });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comparisons_of_both_halves() {
        let values = [0, 1, 7, 8, 0xffff_ffff, 0x1_0000_0000, 0x1_0000_0001, 0x2_0000_0000, 0x1_ffff_ffff, 0xff_ffe0_0000, u64::MAX];
        for v in values {
            for a in values.iter().flat_map(|&x| [x, x.wrapping_add(1), x.wrapping_sub(1)]) {
                let run = |c: Cond| {
                    let p = filter(&[Rule { nr: 5, when: vec![c] }], TRAP);
                    eval(&p, 5, ARCH_AARCH64, 0, [a, 0, 0, 0, 0, 0]) == Some(ALLOW)
                };
                assert_eq!(run(Cond::Eq(Field::Arg(0), v)), a == v, "{a:#x} == {v:#x}");
                assert_eq!(run(Cond::AtMost(Field::Arg(0), v)), a <= v, "{a:#x} <= {v:#x}");
                assert_eq!(run(Cond::AtLeast(Field::Arg(0), v)), a >= v, "{a:#x} >= {v:#x}");
                assert_eq!(run(Cond::Within3(Field::Arg(0))), a <= 7, "{a:#x} within 3");
            }
        }
    }

    #[test]
    fn another_architecture_is_killed() {
        let p = filter(&[Rule { nr: 5, when: vec![] }], TRAP);
        assert_eq!(eval(&p, 5, 0x4000_0028, 0, [0; 6]), Some(KILL_PROCESS));
        assert_eq!(eval(&p, 6, ARCH_AARCH64, 0, [0; 6]), Some(TRAP));
    }
}
