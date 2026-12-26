//! QEMU's `in_asm` log joined with its `hotblocks` plugin's table.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::io::{self, BufRead};

use simee_emu_x86dec::{Fault, Insn, Mode, Model, decode};

use crate::second::{self, Verdict};

/// Who ran a block, as far as its address and the time it was first seen say.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Place {
    /// Before the first block in the kernel's half: QEMU's firmware and the kernel's own unpacker.
    Loader,
    /// Below 1 MiB after that: the kernel's real-mode start of the other vCPUs.
    Trampoline,
    Kernel,
    User64,
    User32,
}

/// The start of the kernel's half of the address space.
const KERNEL: u64 = 1 << 63;

struct Block {
    bytes: Box<[u8]>,
    /// Where QEMU's disassembler put each instruction.
    starts: Vec<u16>,
    mode: Option<Mode>,
    early: bool,
    /// How many times QEMU translated exactly these bytes here.
    translated: u64,
}

/// A block of the log, as it is read.
#[derive(Default)]
struct Open {
    pc: Option<u64>,
    bytes: Vec<u8>,
    starts: Vec<u16>,
    says64: bool,
    says32: bool,
}

/// The counts of one run.
#[derive(Default)]
pub struct Run {
    /// (form, place) to (executed, different instructions seen).
    forms: BTreeMap<(String, Place), (u64, u64)>,
    /// CPUID features by form, for the table.
    features: BTreeMap<String, String>,
    notes: Vec<(String, u64)>,
    differ: BTreeMap<String, u64>,
    /// Where QEMU's disassembler and ours part, and what neither mode decodes, by instructions executed.
    odd: BTreeMap<String, u64>,
}

/// Reads the log and counts.
pub fn record(log: impl BufRead) -> io::Result<Run> {
    let mut blocks: HashMap<u64, Vec<Block>> = HashMap::new();
    let mut hot: Vec<(u64, u64, u64)> = Vec::new();
    let (mut open, mut early, mut translated) = (Open::default(), true, 0u64);
    for line in log.split(b'\n') {
        let line = line?;
        let line = String::from_utf8_lossy(&line);
        if let Some((pc, rest)) = address(&line) {
            if let Some(rest) = rest.strip_prefix(':') {
                open.line(pc, rest);
                continue;
            }
            if let Some(row) = hot_row(pc, rest) {
                hot.push(row);
            }
        }
        if let Some(pc) = open.pc {
            early &= pc < KERNEL;
            translated += 1;
            open.close(pc, early, blocks.entry(pc).or_default());
            open = Open::default();
        }
    }
    let mut run = Run::default();
    run.note("blocks translated", translated);
    run.note("blocks counted", hot.len() as u64);
    run.count(&blocks, &hot);
    Ok(run)
}

/// `0x1234` at the start of a line, and what follows.
fn address(line: &str) -> Option<(u64, &str)> {
    let hex = line.strip_prefix("0x")?;
    let end = hex.find(|c: char| !c.is_ascii_hexdigit()).unwrap_or(hex.len());
    Some((u64::from_str_radix(&hex[..end], 16).ok()?, &hex[end..]))
}

/// `pc, translations, instructions, executions`: the last two.
fn hot_row(pc: u64, rest: &str) -> Option<(u64, u64, u64)> {
    let mut n = rest.strip_prefix(',')?.split(',').map(|f| f.trim().parse::<u64>());
    let (Some(Ok(_)), Some(Ok(insns)), Some(Ok(runs)), None) = (n.next(), n.next(), n.next(), n.next()) else { return None };
    Some((pc, insns, runs))
}

impl Open {
    /// `:  48 89 e5   movq  %rsp, %rbp`, the address already read.
    fn line(&mut self, pc: u64, rest: &str) {
        let start = *self.pc.get_or_insert(pc);
        let at = self.bytes.len();
        if pc.wrapping_sub(start) != at as u64 {
            return;
        }
        let mut rest = rest.trim_start();
        while let Some(b) = rest.get(..2).and_then(|h| u8::from_str_radix(h, 16).ok()) {
            self.bytes.push(b);
            rest = &rest[2..];
            match rest.strip_prefix(' ') {
                Some(r) if !r.starts_with(' ') => rest = r,
                _ => break,
            }
        }
        let text = rest.trim();
        // A long instruction's last bytes are on a line of their own, with no text.
        if !text.is_empty() {
            self.starts.push(at as u16);
            // Only 64-bit code names a 64-bit register, or R8 to R15.
            let regs = || text.split('%').skip(1);
            self.says64 |= regs().any(|r| r.starts_with('r'));
            // A 32-bit address or stack slot; in 64-bit code only behind a prefix compilers don't emit.
            self.says32 |= text.contains("(%e")
                || text.contains(",%e") && text.contains('(')
                || (text.starts_with("push") || text.starts_with("pop")) && text.contains("%e");
        }
    }

    fn close(self, pc: u64, early: bool, here: &mut Vec<Block>) {
        if let Some(same) = here.iter_mut().find(|b| *b.bytes == *self.bytes) {
            same.translated += 1;
            return;
        }
        let mode = match (self.says64, self.says32) {
            _ if pc >= 1 << 32 => Some(Mode::Bits64),
            (true, _) => Some(Mode::Bits64),
            (false, true) => Some(Mode::Bits32),
            _ => None,
        };
        here.push(Block { bytes: self.bytes.into(), starts: self.starts, mode, early, translated: 1 });
    }
}

/// The block's instructions in `mode`, if they start where QEMU's disassembler says.
fn insns(block: &Block, pc: u64, mode: Mode) -> (Vec<Result<Insn, Fault>>, bool) {
    let (mut out, mut at, mut starts) = (Vec::new(), 0, Vec::new());
    while at < block.bytes.len() {
        let one = decode(&Model::EVERY, mode, &block.bytes[at..], pc.wrapping_add(at as u64));
        starts.push(at as u16);
        at += one.as_ref().map_or(1, Insn::len);
        out.push(one);
    }
    let agree = starts == block.starts && out.iter().all(Result::is_ok);
    (out, agree)
}

impl Run {
    fn note(&mut self, what: &str, n: u64) {
        self.notes.push((what.into(), n));
    }

    fn count(&mut self, blocks: &HashMap<u64, Vec<Block>>, hot: &[(u64, u64, u64)]) {
        // Which kind of code each megabyte below 4 GiB holds, for the blocks whose text doesn't say.
        let mut votes: HashMap<u64, i64> = HashMap::new();
        for (pc, here) in blocks {
            for b in here {
                *votes.entry(pc >> 20).or_default() += match b.mode {
                    Some(Mode::Bits64) => 1,
                    Some(Mode::Bits32) => -1,
                    _ => 0,
                };
            }
        }
        let (mut unmatched, mut shared, mut guessed, mut total) = (0u64, 0u64, 0u64, 0u64);
        let (mut misplaced, mut undecoded, mut compared, mut known, mut refused) = (0u64, 0u64, 0u64, 0u64, 0u64);
        let mut seen: HashSet<(Mode, [u8; 15], u8, Place)> = HashSet::new();
        let mut checked: HashSet<(Mode, [u8; 15], u8)> = HashSet::new();
        for &(pc, n, runs) in hot {
            total += n * runs;
            let mut found = Vec::new();
            for b in blocks.get(&pc).into_iter().flatten() {
                let mode = b.mode.unwrap_or_else(|| {
                    if pc < 1 << 20 {
                        return if insns(b, pc, Mode::Bits16).1 { Mode::Bits16 } else { Mode::Bits32 };
                    }
                    let (long, short) = (insns(b, pc, Mode::Bits64).1, insns(b, pc, Mode::Bits32).1);
                    let wide = if long == short { votes.get(&(pc >> 20)).is_none_or(|v| *v >= 0) } else { long };
                    if wide { Mode::Bits64 } else { Mode::Bits32 }
                });
                let (list, agree) = insns(b, pc, mode);
                if list.len() as u64 == n {
                    found.push((b, mode, list, agree));
                }
            }
            let all: u64 = found.iter().map(|(b, ..)| b.translated).sum();
            if all == 0 {
                unmatched += n * runs;
                continue;
            }
            if found.len() > 1 {
                shared += n * runs;
            }
            for (b, mode, list, agree) in found {
                // Different code at one address (another process, or code written again): by how often
                // each was translated.
                let runs = (u128::from(runs) * u128::from(b.translated) / u128::from(all)) as u64;
                if b.mode.is_none() {
                    guessed += n * runs;
                }
                if !agree {
                    misplaced += n * runs;
                    *self.odd.entry(format!("split differently at\t{}", parting(&list, &b.starts))).or_default() += n * runs;
                }
                let place = match pc {
                    _ if b.early => Place::Loader,
                    KERNEL.. => Place::Kernel,
                    0..0x10_0000 => Place::Trampoline,
                    _ if mode == Mode::Bits64 => Place::User64,
                    _ => Place::User32,
                };
                let mut at = 0;
                for one in list {
                    let i = match one {
                        Ok(i) => i,
                        Err(e) => {
                            undecoded += runs;
                            *self.odd.entry(format!("not decoded\t{place:?} {mode:?} {e:?}")).or_default() += runs;
                            at += 1;
                            continue;
                        }
                    };
                    let bytes = &b.bytes[at..at + i.len()];
                    at += i.len();
                    let mut key = [0; 15];
                    key[..bytes.len()].copy_from_slice(bytes);
                    let name = form_name(&i);
                    if !self.features.contains_key(&name) {
                        let list: Vec<String> = i.form().cpuid_features().iter().map(|f| format!("{f:?}")).collect();
                        self.features.insert(name.clone(), list.join("+"));
                    }
                    let e = self.forms.entry((name, place)).or_default();
                    e.0 += runs;
                    e.1 += u64::from(seen.insert((mode, key, i.len() as u8, place)));
                    if place != Place::Loader
                        && Model::ANDROID.missing(i.form()).is_some()
                        && decode(&Model::ANDROID, mode, bytes, 0).is_err()
                    {
                        refused += runs;
                    }
                    if checked.insert((mode, key, i.len() as u8)) {
                        compared += 1;
                        match second::compare(&Model::EVERY, mode, bytes, 0x1000) {
                            Verdict::Same => {}
                            Verdict::Known(why) => {
                                known += 1;
                                *self.differ.entry(format!("known: {why}")).or_default() += 1;
                            }
                            Verdict::Differ(why) => *self.differ.entry(why).or_default() += 1,
                        }
                    }
                }
            }
        }
        self.note("instructions executed", total);
        self.note("executed in blocks the log doesn't have", unmatched);
        self.note("executed at an address that held different code", shared);
        self.note("executed in blocks whose code size is inferred", guessed);
        self.note("executed in blocks QEMU's disassembler split differently", misplaced);
        self.note("executed but not decoded", undecoded);
        self.note("executed outside Model::ANDROID", refused);
        self.note("different instructions compared with the second decoder", compared);
        self.note("known differences from it", known);
        self.note("other differences from it", self.differ.iter().filter(|(k, _)| !k.starts_with("known")).map(|(_, n)| n).sum());
    }
}

/// The form of the first instruction QEMU's disassembler ends elsewhere than we do.
fn parting(list: &[Result<Insn, Fault>], theirs: &[u16]) -> String {
    let mut at = 0;
    for (n, one) in list.iter().enumerate() {
        let Ok(i) = one else { return "not decoded".into() };
        at += i.len();
        if n + 1 < list.len() && theirs.get(n + 1).map(|s| usize::from(*s)) != Some(at) || n + 1 == list.len() && theirs.len() != list.len()
        {
            return form_name(i);
        }
    }
    "the same places".into()
}

/// The form, with the prefixes that make it another operation.
pub fn form_name(i: &Insn) -> String {
    let prefix = match (i.lock(), i.rep(), i.repne()) {
        (true, ..) => "lock ",
        (_, true, _) => "rep ",
        (.., true) => "repne ",
        _ => "",
    };
    format!("{prefix}{:?}", i.form())
}

impl fmt::Display for Run {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (what, n) in &self.notes {
            writeln!(f, "# {what}\t{n}")?;
        }
        for (what, n) in &self.differ {
            writeln!(f, "# decoder difference\t{n}\t{what}")?;
        }
        for (what, n) in &self.odd {
            writeln!(f, "# {what}\t{n}")?;
        }
        writeln!(f, "form\tfeature\tplace\texecuted\tdistinct")?;
        for ((form, place), (executed, distinct)) in &self.forms {
            let feature = self.features.get(form).map_or("", String::as_str);
            writeln!(f, "{form}\t{feature}\t{place:?}\t{executed}\t{distinct}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = "\
----------------
IN:
0x000ffff0:  31 c0                    xorl     %eax, %eax

----------------
IN: startup
0xffffffff81000000:  48 89 e5                 movq     %rsp, %rbp
0xffffffff81000003:  48 b8 88 77 66 55 44 33  movabsq  $0x1122334455667788, %rax
0xffffffff8100000b:  22 11

----------------
IN:
0x70001000:  55                       pushl    %ebp
0x70001001:  40                       incl     %eax
----------------
IN:
0x7f0000001000:  f0 0f b1 0f              lock cmpxchgl %ecx, (%rdi)

collected 4 entries in the hash table
pc, tcount, icount, ecount
0xffffffff81000000, 1, 2, 10
0x7f0000001000, 1, 1, 7
0x70001000, 1, 2, 5
0x0000ffff0, 1, 1, 1
0x1234, 1, 3, 2
";

    #[test]
    fn joins_blocks_with_their_counts() {
        let run = record(LOG.as_bytes()).expect("reads");
        let executed = |form: &str, place| run.forms.get(&(form.to_string(), place)).map(|e| e.0);
        assert_eq!(executed("Mov_r64_rm64", Place::Kernel).or(executed("Mov_rm64_r64", Place::Kernel)), Some(10));
        assert_eq!(executed("Mov_r64_imm64", Place::Kernel), Some(10));
        assert_eq!(executed("lock Cmpxchg_rm32_r32", Place::User64), Some(7));
        // 40 is a REX prefix in 64-bit code; the pushl says this isn't.
        assert_eq!(executed("Inc_r32", Place::User32), Some(5));
        assert_eq!(run.forms.keys().filter(|(_, p)| *p == Place::Loader).count(), 1);
        let note = |what: &str| run.notes.iter().find(|(w, _)| w == what).map(|n| n.1);
        assert_eq!(note("instructions executed"), Some(20 + 7 + 10 + 1 + 6));
        assert_eq!(note("executed in blocks the log doesn't have"), Some(6));
        assert_eq!(note("other differences from it"), Some(0), "{:?}", run.differ);
    }

    #[test]
    fn different_code_at_one_address_is_split_by_translations() {
        let one = "IN:\n0x7f0000001000:  90  nop\n\n";
        let two = "IN:\n0x7f0000001000:  f4  hlt\n\n";
        let log = format!("{one}{one}{one}{two}0x7f0000001000, 4, 1, 100\n");
        let run = record(log.as_bytes()).expect("reads");
        assert_eq!(run.forms.get(&("Hlt".into(), Place::Loader)).map(|e| e.0), Some(25));
    }
}
