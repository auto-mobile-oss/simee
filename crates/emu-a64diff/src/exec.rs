//! Running instructions on an executor and saying what came of it.
//!
//! An [`Executor`] runs a few words from a [`State`] on a memory [`Image`] and answers with an
//! [`Outcome`], the state after it and the memory. The interpreter ([`Interpreter`]) is one; the
//! host's CPU is another (`tests/common`); the translator, when it exists, is a third that
//! implements the same trait and goes through [`compare`] against either. Nothing here needs an
//! arm64 host.

use std::fmt::Write as _;
use std::ops::Range;

use emu_a64cpu::{CpuState, class};
use emu_a64interp::{Mmu, Step, step};

use crate::guest::{Access, BASE, CODE, DATA, Guest, MEMORY, PAGES, TABLE};

/// The registers a case sets and reads back. X1, X2 and SP hold guest addresses when they point
/// into the image: an executor that runs the words where the memory isn't at [`DATA`] translates
/// them, and its own addresses back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    /// X0 to X7.
    pub x: [u64; 8],
    pub sp: u64,
    pub v: [u128; 32],
    pub fpcr: u64,
    pub fpsr: u64,
    /// NZCV in its register position (bits 31:28).
    pub nzcv: u64,
}

impl State {
    pub fn new() -> State {
        State { x: [0; 8], sp: DATA + BASE as u64, v: [0; 32], fpcr: 0, fpsr: 0, nzcv: 0 }
    }
}

impl Default for State {
    fn default() -> State {
        State::new()
    }
}

/// The memory a case runs on: [`MEMORY`] bytes at [`DATA`] with what EL0 may do with each page.
/// Only `window` is copied in and compared; a case's accesses stay inside it.
#[derive(Clone, Debug)]
pub struct Image {
    pub bytes: Vec<u8>,
    pub access: Vec<Access>,
    pub window: Range<usize>,
}

impl Image {
    pub fn new(bytes: Vec<u8>) -> Image {
        assert_eq!(bytes.len(), MEMORY);
        Image { bytes, access: vec![Access::ReadWrite; PAGES], window: BASE - 0x1_1000..BASE + 0x1_1000 }
    }
}

/// Why an access was refused, in what both a CPU's and a software executor's syndrome say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// A translation or permission fault: nothing is mapped there that EL0 may use that way.
    Denied,
    /// The address wasn't aligned as the instruction or the memory type needs.
    Alignment,
    /// Anything else, with the data fault status code if known.
    Other(Option<u8>),
}

/// What an instruction came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Every word ran.
    Done,
    /// A data abort.
    Fault {
        /// `FAR_EL1`: the address of the access, or where in its second page it faulted.
        address: u64,
        write: bool,
        why: Refusal,
    },
    /// The instruction is undefined, or the CPU refused it.
    Undefined,
    /// Another exception: its class (`ESR_EL1` bits 31:26) and the instruction specific bits.
    Trap { class: u8, iss: u32 },
}

/// What an executor made of a case.
#[derive(Clone, Debug)]
pub struct Run {
    pub outcome: Outcome,
    /// Where the registers were when it ended: after the last word that ran.
    pub state: State,
    /// The PC and X30 it ended on, for an executor that knows them (a CPU that runs a program
    /// follows its branches; the host's runs words one at a time).
    pub end: Option<(u64, u64)>,
}

/// Something that runs A64 words.
pub trait Executor {
    fn name(&self) -> String;

    /// Runs `words` one after the other from `state` on `image`, which it updates. It stops at the
    /// first that isn't [`Outcome::Done`]. The words may read and write the memory and nothing
    /// else outside the registers in [`State`].
    fn run(&mut self, words: &[u32], state: &State, image: &mut Image) -> Run;
}

/// An executor that follows the program where its branches lead: `steps` instructions from
/// [`CODE`], however many words there are. `run` is the case of a straight line, `steps` words.
pub trait Flow: Executor {
    fn run_flow(&mut self, words: &[u32], steps: usize, state: &State, image: &mut Image) -> Run;
}

/// The interpreter as an [`Executor`]: EL0, 4 KiB pages, translation on, a fresh TLB for each run
/// unless `warm`, which keeps what it learned (what a long run does).
pub struct Interpreter {
    mmu: Mmu,
    warm: bool,
    /// The page permissions of the last run, whose translations the `Mmu` may still hold.
    last_access: Vec<Access>,
    pub cpacr: u64,
    /// `SCTLR_EL1` bits set besides what EL0 with translation on needs: `SA0` (bit 4), which Linux
    /// sets, checks the alignment of an SP base.
    pub sctlr: u64,
}

impl Interpreter {
    pub fn new() -> Interpreter {
        Interpreter { mmu: Mmu::new(), warm: true, last_access: Vec::new(), cpacr: 3 << 20, sctlr: 0 }
    }

    /// One that forgets its TLB and decoded words between runs.
    pub fn cold() -> Interpreter {
        Interpreter { warm: false, ..Interpreter::new() }
    }
}

impl Default for Interpreter {
    fn default() -> Interpreter {
        Interpreter::new()
    }
}

/// What a data abort's syndrome says of why.
pub fn refusal(syndrome: u32) -> Refusal {
    match (syndrome & 0x3f) as u8 {
        0x21 => Refusal::Alignment,
        // Translation and permission faults, at any level; the access flag too.
        0x04..=0x0f => Refusal::Denied,
        status => Refusal::Other(Some(status)),
    }
}

impl Executor for Interpreter {
    fn name(&self) -> String {
        if self.warm { "interpreter".into() } else { "interpreter, cold".into() }
    }

    fn run(&mut self, words: &[u32], state: &State, image: &mut Image) -> Run {
        self.run_flow(words, words.len(), state, image)
    }
}

impl Flow for Interpreter {
    fn run_flow(&mut self, words: &[u32], steps: usize, state: &State, image: &mut Image) -> Run {
        // The `Mmu` flushes only when a translation register changes, and the images differ in
        // permissions alone.
        if !self.warm || self.last_access != image.access {
            self.mmu = Mmu::new();
            self.last_access.clone_from(&image.access);
        }
        let window = image.window.clone();
        let mut memory = vec![0; MEMORY];
        memory[window.clone()].copy_from_slice(&image.bytes[window.clone()]);
        let mut guest = Guest::paged(memory, image.access.clone());
        guest.words = words.to_vec();
        let mut cpu = CpuState::new(0);
        cpu.pstate.el = 0;
        cpu.pstate.sp_sel = false;
        cpu.pc = CODE;
        cpu.x[..8].copy_from_slice(&state.x);
        cpu.sp_el0 = state.sp;
        cpu.fp.v = state.v;
        cpu.fp.fpcr = state.fpcr;
        cpu.fp.fpsr = state.fpsr;
        cpu.pstate.nzcv = (state.nzcv >> 28) as u8;
        // 4 KiB pages, a 39-bit space from TTBR0, Normal memory; `DC ZVA` and cache maintenance by
        // address at EL0, as Linux sets them.
        cpu.sys.tcr = 25 | (1 << 23);
        cpu.sys.ttbr0 = TABLE;
        cpu.sys.mair = 0xff;
        cpu.sys.sctlr |= 1 | (1 << 14) | (1 << 26) | self.sctlr;
        cpu.sys.cpacr = self.cpacr;
        let mut outcome = Outcome::Done;
        for _ in 0..steps {
            match step(&mut cpu, &mut self.mmu, &mut guest) {
                Step::Next => {}
                Step::Exception(e) => {
                    let class = (e.syndrome >> 26) as u8;
                    outcome = match class {
                        0 => Outcome::Undefined,
                        c if u32::from(c) == class::DATA_ABORT_LOWER => {
                            Outcome::Fault { address: e.address.unwrap_or(0), write: e.syndrome & (1 << 6) != 0, why: refusal(e.syndrome) }
                        }
                        c => Outcome::Trap { class: c, iss: e.syndrome & 0x00ff_ffff },
                    };
                    break;
                }
                // Not what these words do at EL0.
                other => panic!("{other:?}"),
            }
        }
        image.bytes[window.clone()].copy_from_slice(&guest.memory[window]);
        let mut after = state.clone();
        after.x.copy_from_slice(&cpu.x[..8]);
        // An exception leaves the CPU on EL1's stack.
        after.sp = cpu.sp_el0;
        after.v = cpu.fp.v;
        after.fpcr = cpu.fp.fpcr;
        after.fpsr = cpu.fp.fpsr;
        after.nzcv = u64::from(cpu.pstate.nzcv) << 28;
        Run { outcome, state: after, end: Some((cpu.pc, cpu.x[30])) }
    }
}

/// What two executors may differ on, with the reason each has.
#[derive(Clone, Debug, Default)]
pub struct Allowed {
    /// NZCV bits that may differ (in register position).
    pub nzcv: u64,
    /// `FPSR` bits.
    pub fpsr: u64,
    /// Bytes a faulting store may have partly written: an access that crosses into a page that
    /// faults may or may not have written the part before it.
    pub memory: Option<Range<usize>>,
    /// Faults aren't compared bit for bit: the CPUs differ in which byte of a split access a
    /// fault names.
    pub fault_page_only: bool,
    /// Bytes on each side of a fault's address whose memory isn't compared: an access that crossed
    /// into the page that faulted may have written the part before it, or not.
    pub fault_spill: usize,
    /// Whether an alignment fault's direction (read or write) isn't compared: for an atomic, which
    /// is both, the architecture leaves it to the CPU.
    pub alignment_direction: bool,
    /// Whether, when both fault, only the base register and SP are compared: a load of several
    /// registers that faults at one may have written the others, or not.
    pub partial_loads: bool,
}

/// Where two runs differ, as text, or `None`.
pub fn differences(first: (&str, &Run, &Image), second: (&str, &Run, &Image), allowed: &Allowed) -> Option<String> {
    let mut out = String::new();
    let (a, b) = (first.1, second.1);
    let same_outcome = match (a.outcome, b.outcome) {
        (Outcome::Fault { address: x, write: w, why: y }, Outcome::Fault { address: x2, write: w2, why: y2 }) => {
            let address = if allowed.fault_page_only { x >> 12 == x2 >> 12 } else { x == x2 };
            address && (w == w2 || (allowed.alignment_direction && y == Refusal::Alignment)) && y == y2
        }
        (p, q) => p == q,
    };
    if !same_outcome {
        let _ = writeln!(out, "  outcome: {} {:?}, {} {:?}", first.0, a.outcome, second.0, b.outcome);
    }
    // After an abort both leave the registers as they were; what matters is that they agree.
    let (s, t) = (&a.state, &b.state);
    let partial = allowed.partial_loads && matches!((a.outcome, b.outcome), (Outcome::Fault { .. }, Outcome::Fault { .. }));
    if let (Some((pc, lr)), Some((pc2, lr2))) = (a.end, b.end) {
        if pc != pc2 {
            let _ = writeln!(out, "  pc: {} {pc:x}, {} {pc2:x}", first.0, second.0);
        }
        if lr != lr2 {
            let _ = writeln!(out, "  x30: {} {lr:x}, {} {lr2:x}", first.0, second.0);
        }
    }
    for n in 0..8 {
        if s.x[n] != t.x[n] && !(partial && n != 1) {
            let _ = writeln!(out, "  x{n}: {} {:x}, {} {:x}", first.0, s.x[n], second.0, t.x[n]);
        }
    }
    if s.sp != t.sp {
        let _ = writeln!(out, "  sp: {} {:x}, {} {:x}", first.0, s.sp, second.0, t.sp);
    }
    for n in 0..32 {
        if s.v[n] != t.v[n] && !partial {
            let _ = writeln!(out, "  v{n}: {} {:032x}\n       {} {:032x}", first.0, s.v[n], second.0, t.v[n]);
        }
    }
    if s.fpcr != t.fpcr {
        let _ = writeln!(out, "  fpcr: {} {:08x}, {} {:08x}", first.0, s.fpcr, second.0, t.fpcr);
    }
    if (s.fpsr ^ t.fpsr) & !allowed.fpsr != 0 {
        let _ = writeln!(out, "  fpsr: {} {:08x}, {} {:08x}", first.0, s.fpsr, second.0, t.fpsr);
    }
    if (s.nzcv ^ t.nzcv) & !allowed.nzcv != 0 {
        let _ = writeln!(out, "  nzcv: {} {:x}, {} {:x}", first.0, s.nzcv >> 28, second.0, t.nzcv >> 28);
    }
    let window = first.2.window.clone();
    let mut skip: Vec<Range<usize>> = allowed.memory.iter().cloned().collect();
    for run in [first.1, second.1] {
        if let Outcome::Fault { address, .. } = run.outcome
            && let Some(at) = address.checked_sub(DATA)
        {
            let at = at as usize;
            skip.push(at.saturating_sub(allowed.fault_spill)..at + allowed.fault_spill);
        }
    }
    let differs = |i: &usize| !skip.iter().any(|r| r.contains(i)) && first.2.bytes[*i] != second.2.bytes[*i];
    // Memory is nearly always the same, and a slice comparison says so thousands of times faster
    // than asking byte by byte.
    let same = first.2.bytes[window.clone()] == second.2.bytes[window.clone()];
    if !same && let Some(at) = window.clone().find(differs) {
        let count = window.filter(differs).count();
        let _ = writeln!(
            out,
            "  memory: {count} bytes differ, the first at {:#x} ({:#x} here, {:#x} there)",
            DATA + at as u64,
            first.2.bytes[at],
            second.2.bytes[at]
        );
    }
    (!out.is_empty()).then_some(out)
}

/// Runs `words` on both from `state` on copies of `image` and says where they differ. `reference`
/// is the one that is right when they do: the CPU, or the interpreter.
pub fn compare(
    reference: &mut dyn Executor,
    other: &mut dyn Executor,
    words: &[u32],
    state: &State,
    image: &Image,
    allowed: &Allowed,
) -> Option<String> {
    let (mut one, mut two) = (image.clone(), image.clone());
    let first = reference.run(words, state, &mut one);
    let second = other.run(words, state, &mut two);
    let (name_one, name_two) = (reference.name(), other.name());
    differences((&name_one, &first, &one), (&name_two, &second, &two), allowed).map(|d| format!("{words:08x?} from {state:x?}:\n{d}"))
}
