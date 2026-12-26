//! With `EMU_X86_CHECK=1` every block runs twice: first interpreted, on a copy of the registers and with its stores kept
//! aside, and then as it was generated. Where the generated code stops, the two have to agree.
//!
//! `EMU_X86_CHECK=100` does so for the first 100 runs of each block. A kernel boots in minutes that way; with every run
//! checked its clock ticks faster than it gets on.
//!
//! A run that is compared stops at the block's end. When a vCPU is through with a block's runs, its jump cache may have it, and once every
//! vCPU is, exits are linked to it and from it (`passed.rs`). A link, and what is behind a returned call, is then run but not compared:
//! a mistake there shows in a later block, or not at all. With every run checked nothing is linked.
//!
//! A device's thread that writes to memory in between looks like a mistake, so this is for finding one, not for tests that have to pass.
//! Another vCPU's stores are dealt with (`Counters::rechecked`), and so are those to host memory that is mapped for the guest ([`Theirs`]).

use std::collections::{BTreeMap, HashMap, HashSet};

use emu_x86cpu::{CpuState, Exception, Fpu, Segment, rflags, seg};
use emu_x86dec::{Fault, Insn, MAX_LEN, Mode, Op, Uses, decode};
use emu_x86interp::{By, Env, Flush, Random, Step, step};
use emu_x86run::{Left, Memory};
use emu_x86walk::{Access, Operation};

use crate::mmu::Bus;

/// More than a block has.
const MOST: usize = 80;
/// How often it goes on with one repeated instruction, by a page each time.
const REPEATS: usize = 4;
/// Of the FXSAVE image, what is compared: FCW, FSW and FTW, then MXCSR, then the registers. The pointers to
/// the last x87 instruction hold a linear address in one and nothing in the other.
const COMPARED: [std::ops::Range<usize>; 3] = [0..5, 24..28, 32..416];

/// Why a trace says nothing about where generated code stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Short {
    /// It went on in a repeated instruction for longer than [`REPEATS`], or the two stopped at different counts.
    Rep,
    /// Past an instruction that reaches more than registers and RAM, or reads a clock or a random number.
    Reach,
    /// The two differ in what host memory that is mapped for the guest had in it, or in what came of that. Others write there, the
    /// renderer say, and nobody tells.
    Shared,
    /// Past [`MOST`] instructions.
    Long,
}

impl Short {
    /// `Counters::in_part` has them in their order here.
    pub const COUNT: usize = Short::Long as usize + 1;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Same,
    /// As far as the trace goes, or not at all: the end wasn't compared.
    Partly(Short),
    /// What generated code has done otherwise.
    Wrong(String),
}

/// How often blocks were checked, and how often only in part.
#[derive(Default)]
pub(crate) struct Checks {
    all: u64,
    partly: BTreeMap<Short, u64>,
}

impl Checks {
    pub fn add(&mut self, verdict: &Verdict) {
        self.all += 1;
        if let Verdict::Partly(why) = verdict {
            *self.partly.entry(*why).or_default() += 1;
        }
    }

    pub fn report(&self) -> String {
        let mut text = format!("{:>14} runs of blocks checked\n", self.all);
        for (why, n) in &self.partly {
            text += &format!(
                "{n:>14} checked in part: {}\n",
                match why {
                    Short::Rep => "a repeated instruction stopped elsewhere",
                    Short::Reach => "past what only the machine can do",
                    Short::Shared => "another result, from memory that others have too",
                    Short::Long => "past the last instruction followed",
                }
            );
        }
        text
    }
}

/// What the interpreter made of the instructions from RIP on.
pub(crate) struct Trace {
    /// Before each instruction, and after the last: the registers, how many of `writes` were made, and the flags that the
    /// manual leaves open there.
    states: Vec<At>,
    path: Vec<Insn>,
    /// The FXSAVE images, one for each state that has another than the one before.
    images: Vec<Fpu>,
    writes: Vec<(u64, u8)>,
    /// What was read: by which instruction, from where on, and how much.
    reads: Vec<(usize, u64, usize)>,
    /// It has read or written mapped host memory.
    shared: bool,
    /// The one that the interpreter couldn't do, after those of `path`.
    failed: Option<Insn>,
    /// Why it ends before the block may.
    cut: Option<Short>,
    /// Where generated code doesn't stop as the interpreter did, at the clock say: the registers that the rest of the block writes.
    rest: Option<u64>,
    /// The last access that the interpreter got no page for.
    fault: Option<(u64, Exception)>,
}

struct At {
    rip: u64,
    gpr: [u64; 16],
    rflags: u64,
    /// CS and SS, and the bases that `swapgs` exchanges.
    system: ([Segment; 2], [u64; 2]),
    /// An `sti` holds interrupts back.
    held: bool,
    image: usize,
    writes: usize,
    open: u64,
}

impl At {
    fn new(s: &CpuState, image: usize, writes: usize, open: u64) -> At {
        At { rip: s.rip, gpr: s.gpr, rflags: s.rflags, system: system(s), held: s.blocked.after_sti, image, writes, open }
    }
}

fn system(s: &CpuState) -> ([Segment; 2], [u64; 2]) {
    ([s.seg[seg::CS], s.seg[seg::SS]], [s.seg[seg::GS].base, s.msr.kernel_gs_base])
}

/// The bus, but for what others would notice.
struct Aside<'a, 'b> {
    bus: &'a mut Bus<'b>,
    writes: Vec<(u64, u8)>,
    /// The last of `writes` to each address.
    last: HashMap<u64, u8>,
    reads: Vec<(usize, u64, usize)>,
    /// How many instructions are done.
    done: usize,
    shared: bool,
    cut: bool,
    /// The page that the block is in: its linear address by 4 KiB, and its frame.
    code: Option<(u64, u64)>,
    fault: Option<(u64, Exception)>,
}

impl Trace {
    pub fn new(s: &CpuState, bus: &mut Bus<'_>) -> Trace {
        let mut s = s.clone();
        let mut aside = Aside {
            bus,
            writes: Vec::new(),
            last: HashMap::new(),
            reads: Vec::new(),
            done: 0,
            shared: false,
            cut: false,
            code: None,
            fault: None,
        };
        let mut images = vec![s.fpu.clone()];
        let mut states = vec![At::new(&s, 0, 0, 0)];
        let mut path = Vec::new();
        let (mut open, mut repeats, mut short, mut rest, mut failed) = (0, 0, None, None, None);
        while states.len() <= MOST {
            let Some(insn) = aside.instruction(&s) else { break };
            let before = aside.writes.len();
            aside.done = path.len();
            // Each reads another time or another random number, or changes who runs next.
            aside.cut |= matches!(insn.op(), Op::Rdtsc | Op::Rdtscp | Op::Rdrand | Op::Rdseed | Op::Hlt);
            // What it pushes, or has in R11, is neither right nor wrong: AF after a shift, say.
            aside.cut |= matches!(insn.op(), Op::Pushfq | Op::Syscall) && open & rflags::ARITHMETIC != 0;
            if aside.cut && insn.op() != Op::Hlt {
                rest = Some(aside.writes_from(&s));
            }
            let ran = if aside.cut { Err(NOTHING) } else { step(&mut s, &mut aside, &insn) };
            if aside.cut || matches!(ran, Err(_) | Ok(Step::Unsupported)) {
                if repeats_a_string(&insn) {
                    // The elements before the one that failed are done.
                    states.push(At::new(&s, images.len() - 1, aside.writes.len(), open));
                    path.push(insn);
                } else {
                    aside.writes.truncate(before);
                }
                failed = Some(insn);
                break;
            }
            let flags = insn.flags();
            let known = if insn.may_keep_flags() { 0 } else { flags.written | flags.cleared | flags.set };
            open = open & !known | flags.undefined;
            if images.last().is_some_and(|i| i.0 != s.fpu.0) {
                images.push(s.fpu.clone());
            }
            states.push(At::new(&s, images.len() - 1, aside.writes.len(), open));
            path.push(insn);
            repeats += usize::from(ran == Ok(Step::Repeat));
            if repeats > REPEATS {
                short = Some(Short::Rep);
                break;
            }
            if insn.ends_block() && ran != Ok(Step::Repeat) {
                break;
            }
        }
        // Generated code may be further in a long `rep` than this.
        let cut = short.or(aside.cut.then_some(Short::Reach)).or((states.len() > MOST).then_some(Short::Long));
        let Aside { writes, reads, shared, fault, .. } = aside;
        Trace { states, path, images, writes, reads, shared, failed, cut, rest, fault }
    }

    pub fn fault(&self) -> Option<(u64, Exception)> {
        self.fault
    }

    /// Whether generated code that stopped with `s` has done the same.
    pub fn compare(&self, s: &CpuState, memory: &Memory, left: &Left) -> Verdict {
        let there: Vec<_> = self.states.iter().filter(|t| t.rip == s.rip).collect();
        if let (true, Some(why)) = (there.is_empty(), self.cut) {
            return Verdict::Partly(why);
        }
        let mut wrong = String::from("generated code went where the interpreter didn't");
        for t in &there {
            match self.differs(t, s, memory, &Theirs::default()) {
                Some(difference) => wrong = difference,
                None => return Verdict::Same,
            }
        }
        // It went on from where the trace ends, and has jumped back to an instruction that is in it: a loop that waits for the clock. What
        // the rest of the block doesn't write is still as it was there.
        if let (Some(registers), Some(why), Left::NoBlock { .. }) = (self.rest, self.cut, left)
            && let theirs = (Theirs { registers, anywhere: true, ..Theirs::default() })
            && self.differs(&self.states[self.states.len() - 1], s, memory, &theirs).is_none()
        {
            return Verdict::Partly(why);
        }
        // In the middle of a `rep` each has stopped where it liked.
        let rep = self.path.iter().any(|i| i.pc() == s.rip && repeats_a_string(i));
        if rep && there.iter().any(|t| t.gpr[1] > s.gpr[1]) {
            return Verdict::Partly(Short::Rep);
        }
        if self.shared && self.is_theirs(s, memory) {
            return Verdict::Partly(Short::Shared);
        }
        let path: Vec<_> = self.path.iter().map(|i| format!("{:x}: {:02x?}", i.pc(), i.bytes())).collect();
        let (first, writes) = (&self.states[0], &self.writes);
        Verdict::Wrong(format!(
            "{wrong}\nat {:x}, left by {left:x?}, after {}\nfrom rflags {:x} gpr {:x?}\nto gpr {:x?}\nwrites {writes:x?}",
            s.rip,
            path.join("; "),
            first.rflags,
            first.gpr,
            s.gpr
        ))
    }

    /// Whether another one's stores to mapped host memory explain all of the difference.
    fn is_theirs(&self, s: &CpuState, memory: &Memory) -> bool {
        let ends = self.states.len() - 1;
        let fits = |n: usize| self.differs(&self.states[n], s, memory, &self.theirs(n, memory)).is_none();
        if (0..=ends).any(|n| self.states[n].rip == s.rip && fits(n)) {
            return true;
        }
        match (&self.failed, self.path.last()) {
            // It may have done that one, and then nobody has followed it.
            (Some(_), _) => self.theirs(ends, memory).data,
            // It jumped elsewhere, or didn't jump. For the rest it is as after that instruction.
            (None, Some(last)) => last.ends_block() && self.theirs(ends - 1, memory).data && fits(ends),
            (None, None) => false,
        }
    }

    /// What depends on mapped host memory before instruction `upto`.
    fn theirs(&self, upto: usize, memory: &Memory) -> Theirs {
        let mut t = Theirs { mapped: true, ..Theirs::default() };
        let mut reads = self.reads.iter().peekable();
        for (n, insn) in self.path.iter().chain(&self.failed).enumerate().take(upto + 1) {
            let uses = insn.uses();
            t.data = uses.reads & t.registers != 0;
            while let Some(&(_, at, len)) = reads.next_if(|r| r.0 <= n) {
                t.data |= (at..at + len as u64).any(|at| t.has(at, memory));
            }
            if n == upto {
                break;
            }
            t.registers &= !uses.replaces;
            t.registers |= if t.data { uses.writes } else { 0 };
            for (at, _) in &self.writes[self.states[n].writes..self.states[n + 1].writes] {
                if t.data {
                    t.memory.insert(*at);
                } else {
                    t.memory.remove(at);
                }
            }
        }
        t
    }

    /// The first difference from `t` that isn't in `theirs`.
    fn differs(&self, t: &At, s: &CpuState, memory: &Memory, theirs: &Theirs) -> Option<String> {
        let ours = |uses: u64| theirs.registers & uses == 0;
        for (n, (a, b)) in t.gpr.iter().zip(&s.gpr).enumerate() {
            if a != b && ours(Uses::gpr(n)) {
                return Some(format!("register {n}: {a:x} interpreted, {b:x} generated"));
            }
        }
        let arithmetic = if ours(Uses::FLAGS) { t.open & rflags::ARITHMETIC } else { rflags::ARITHMETIC };
        let system_is_ours = ours(Uses::SYSTEM);
        if (t.rflags ^ s.rflags) & !(if system_is_ours { arithmetic } else { !0 }) != 0 {
            return Some(format!("flags: {:x} interpreted, {:x} generated, {:x} open", t.rflags, s.rflags, t.open));
        }
        if t.system != system(s) && system_is_ours {
            return Some(format!("CS and SS, and GS's bases: {:x?} interpreted, {:x?} generated", t.system, system(s)));
        }
        if t.held != s.blocked.after_sti && system_is_ours {
            return Some(format!("interrupts held back: {} interpreted, {} generated", t.held, s.blocked.after_sti));
        }
        let fpu = &self.images[t.image];
        for range in COMPARED {
            if let Some(at) = range.clone().find(|&at| fpu.0[at] != s.fpu.0[at] && ours(in_image(at))) {
                return Some(format!("byte {at} of the FXSAVE image: {:x} interpreted, {:x} generated", fpu.0[at], s.fpu.0[at]));
            }
        }
        let last: BTreeMap<u64, u8> = self.writes[..t.writes].iter().copied().collect();
        last.into_iter().find_map(|(at, value)| {
            let mut now = [0];
            (!theirs.has(at, memory) && memory.read(at, &mut now) && now[0] != value)
                .then(|| format!("memory at {at:x}: {value:x} interpreted, {:x} generated", now[0]))
        })
    }
}

/// What a store to mapped host memory by somebody else can have changed: what was read there, and all that was made of it. The rest has
/// to agree as in any other block, also after such an access, and so has what an instruction writes that [`Insn::uses`] doesn't know of.
#[derive(Default)]
struct Theirs {
    /// As [`Uses`] has them.
    registers: u64,
    /// All of the mapped memory.
    mapped: bool,
    /// All memory.
    anywhere: bool,
    /// Bytes of RAM.
    memory: HashSet<u64>,
    /// What the next instruction works with: whether a branch is taken, say.
    data: bool,
}

impl Theirs {
    fn has(&self, at: u64, memory: &Memory) -> bool {
        self.anywhere || self.mapped && !memory.is_ram(at) || self.memory.contains(&at)
    }
}

/// Which register byte `at` of the FXSAVE image belongs to (SDM volume 1, table 10-2).
fn in_image(at: usize) -> u64 {
    match at {
        24..28 => Uses::MXCSR,
        160..416 => Uses::vector((at - 160) / 16),
        _ => Uses::X87,
    }
}

/// `movs`, `cmps`, `stos`, `lods` or `scas`, repeated.
fn repeats_a_string(insn: &Insn) -> bool {
    (insn.rep() || insn.repne()) && matches!(insn.bytes().last(), Some(0xa4..=0xa7 | 0xaa..=0xaf))
}

/// What an access answers that isn't made. The instruction doesn't count.
const NOTHING: Exception = Exception::protection(0);

impl Aside<'_, '_> {
    fn translate(&mut self, s: &CpuState, at: u64, access: Access) -> Result<u64, Exception> {
        self.bus.translate(s, at, access).inspect_err(|e| self.fault = Some((at, *e)))
    }

    /// The one at RIP, which may go on in the next page. `None` where it faults.
    fn instruction(&mut self, s: &CpuState) -> Option<Insn> {
        let mut bytes = [0; MAX_LEN];
        let have = self.fetch(s, s.rip, &mut bytes).ok()?;
        let first = decode(self.bus.decodes, Mode::Bits64, &bytes[..have], s.rip);
        if have == MAX_LEN || !matches!(first, Err(Fault::NeedMore)) {
            return first.ok();
        }
        let mut more = [0; MAX_LEN];
        self.fetch(s, s.rip.wrapping_add(have as u64), &mut more).ok()?;
        bytes[have..].copy_from_slice(&more[..MAX_LEN - have]);
        decode(self.bus.decodes, Mode::Bits64, &bytes, s.rip).ok()
    }

    /// The registers that the instructions from RIP to the end of the block write.
    fn writes_from(&mut self, s: &CpuState) -> u64 {
        let (mut s, mut writes) = (s.clone(), 0);
        for _ in 0..MOST {
            let Some(insn) = self.instruction(&s) else { break };
            writes |= insn.uses().writes;
            s.rip = insn.next_pc();
            if insn.ends_block() {
                break;
            }
        }
        writes
    }

    /// Reads the bytes at `at` and answers where each is. `reads`: the instruction does so too.
    fn get(&mut self, s: &CpuState, at: u64, access: Access, into: &mut [u8], reads: bool) -> Result<Vec<u64>, Exception> {
        let room = (0x1000 - (at as usize & 0xfff)).min(into.len());
        let mut places = Vec::with_capacity(into.len());
        let (first, second) = into.split_at_mut(room);
        for (at, part) in [(at, first), (at.wrapping_add(room as u64), second)] {
            if part.is_empty() {
                continue;
            }
            let place = self.translate(s, at, access)?;
            if self.bus.is_apic(place) || !self.bus.memory.read(place, part) {
                self.cut = true;
                return Err(NOTHING);
            }
            self.shared |= !self.bus.memory.is_ram(place);
            if reads {
                self.reads.push((self.done, place, part.len()));
            }
            places.extend((0..part.len() as u64).map(|i| place + i));
        }
        if !self.writes.is_empty() {
            for (to, place) in into.iter_mut().zip(&places) {
                if let Some(value) = self.last.get(place) {
                    *to = *value;
                }
            }
        }
        Ok(places)
    }

    fn keep(&mut self, places: &[u64], bytes: &[u8]) {
        let each = || places.iter().copied().zip(bytes.iter().copied());
        self.writes.extend(each());
        self.last.extend(each());
    }

    fn cut<T>(&mut self, answer: T) -> T {
        self.cut = true;
        answer
    }
}

impl Env for Aside<'_, '_> {
    /// A block comes from one page. If the guest gave that address to another one, the block's own store there may be the first to find it.
    /// A block over two pages is a single instruction, whose bytes are all fetched before it stores.
    fn fetch(&mut self, s: &CpuState, at: u64, into: &mut [u8; 15]) -> Result<usize, Exception> {
        let (number, offset) = (at >> 12, at & 0xfff);
        let by = if s.cpl() == 3 { By::User } else { By::Supervisor };
        if self.code.is_none() {
            self.code = Some((number, self.translate(s, at, Access { kind: Operation::Fetch, by })? & !0xfff));
        }
        let len = into.len().min(0x1000 - offset as usize);
        match self.code {
            Some((page, frame)) if page == number && self.bus.memory.read(frame + offset, &mut into[..len]) => Ok(len),
            _ => self.bus.fetch(s, at, into),
        }
    }
    fn read(&mut self, s: &CpuState, at: u64, by: By, into: &mut [u8]) -> Result<(), Exception> {
        self.get(s, at, Access { kind: Operation::Read, by }, into, true).map(|_| ())
    }
    fn write(&mut self, s: &CpuState, at: u64, by: By, from: &[u8]) -> Result<(), Exception> {
        let places = self.get(s, at, Access { kind: Operation::Write, by }, &mut vec![0; from.len()], false)?;
        self.keep(&places, from);
        Ok(())
    }
    fn update(
        &mut self,
        s: &CpuState,
        at: u64,
        by: By,
        size: usize,
        _: bool,
        f: &mut dyn FnMut(u128) -> Option<u128>,
    ) -> Result<(), Exception> {
        let mut bytes = [0; 16];
        let places = self.get(s, at, Access { kind: Operation::Write, by }, &mut bytes[..size], true)?;
        if let Some(new) = f(u128::from_le_bytes(bytes)) {
            self.keep(&places, &new.to_le_bytes()[..size]);
        }
        Ok(())
    }
    fn plain(&mut self, _: &CpuState, _: u64, _: bool) -> bool {
        false
    }
    fn port_read(&mut self, _: u16, _: &mut [u8]) {
        self.cut(());
    }
    fn port_write(&mut self, _: u16, _: &[u8]) {
        self.cut(());
    }
    fn msr_read(&mut self, _: u32) -> Result<u64, Exception> {
        self.cut(Err(NOTHING))
    }
    fn msr_write(&mut self, _: u32, _: u64) -> Result<(), Exception> {
        self.cut(Err(NOTHING))
    }
    fn cr8(&mut self) -> u8 {
        self.cut(0)
    }
    fn set_cr8(&mut self, _: u8) {
        self.cut(());
    }
    fn flush(&mut self, _: &CpuState, _: Flush) {
        self.cut(());
    }
    fn tsc(&mut self) -> u64 {
        self.cut(0)
    }
    fn set_tsc_offset(&mut self, _: u64) {
        self.cut(());
    }
    fn random(&mut self, _: Random) -> Option<u64> {
        self.cut(None)
    }
    fn cpuid(&mut self, leaf: u32, subleaf: u32) -> [u32; 4] {
        self.bus.cpuid(leaf, subleaf)
    }
    fn vector(&mut self, s: &mut CpuState, insn: &Insn, memory: Option<&mut [u8]>) -> Result<(), Exception> {
        self.bus.vector(s, insn, memory)
    }
}
