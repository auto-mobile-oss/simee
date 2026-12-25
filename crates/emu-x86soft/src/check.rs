//! With `EMU_X86_CHECK=1` every block runs twice: first interpreted, on a copy of the registers and with its stores kept
//! aside, and then as it was generated. Where the generated code stops, the two have to agree.
//!
//! Blocks aren't linked meanwhile, so each stops at its end. A device's thread that writes to memory in between looks
//! like a mistake, so this is for finding one, not for tests that have to pass.

use std::collections::BTreeMap;

use emu_x86cpu::{CpuState, Exception, rflags};
use emu_x86dec::{Insn, MAX_LEN, Mode, Model, Op, decode};
use emu_x86interp::{By, Env, Flush, Step, step};
use emu_x86run::Memory;
use emu_x86walk::{Access, Operation};

use crate::mmu::Bus;

/// More than a block has.
const MOST: usize = 80;
/// Of the FXSAVE image, what is compared: FCW, FSW and FTW, then MXCSR, then the registers. The pointers to
/// the last x87 instruction hold a linear address in one and nothing in the other.
const COMPARED: [std::ops::Range<usize>; 3] = [0..5, 24..28, 32..416];

/// What the interpreter made of the instructions from RIP on.
pub(crate) struct Trace {
    /// Before each instruction, and after the last: the registers, how many of `writes` were made, and the flags that the
    /// manual leaves open there.
    states: Vec<(CpuState, usize, u64)>,
    writes: Vec<(u64, u8)>,
    /// It ends before an instruction that reaches more than registers and RAM.
    cut: bool,
}

/// The bus, but for what others would notice.
struct Aside<'a, 'b> {
    bus: &'a mut Bus<'b>,
    writes: Vec<(u64, u8)>,
    cut: bool,
}

impl Trace {
    pub fn new(s: &CpuState, bus: &mut Bus<'_>) -> Trace {
        let mut s = s.clone();
        let mut aside = Aside { bus, writes: Vec::new(), cut: false };
        let mut states = vec![(s.clone(), 0, 0)];
        let mut open = 0;
        while states.len() <= MOST {
            let mut bytes = [0; MAX_LEN];
            let Ok(have) = aside.fetch(&s, s.rip, &mut bytes) else { break };
            let Ok(insn) = decode(&Model::ANDROID, Mode::Bits64, &bytes[..have], s.rip) else { break };
            let before = aside.writes.len();
            // Each reads another time, or changes who runs next.
            aside.cut |= matches!(insn.op(), Op::Rdtsc | Op::Rdtscp | Op::Hlt);
            let ran = if aside.cut { Err(NOTHING) } else { step(&mut s, &mut aside, &insn) };
            if aside.cut || ran.is_err() {
                aside.writes.truncate(before);
                break;
            }
            let flags = insn.flags();
            let known = if insn.may_keep_flags() { 0 } else { flags.written | flags.cleared | flags.set };
            open = open & !known | flags.undefined;
            states.push((s.clone(), aside.writes.len(), open));
            if insn.ends_block() && ran != Ok(Step::Repeat) {
                break;
            }
        }
        Trace { states, writes: aside.writes, cut: aside.cut }
    }

    /// Panics if generated code that stopped with `s` has done something else.
    pub fn compare(&self, s: &CpuState, memory: &Memory) {
        let there: Vec<_> = self.states.iter().filter(|(t, ..)| t.rip == s.rip).collect();
        if there.is_empty() && self.cut {
            return;
        }
        let mut wrong = String::from("generated code went where the interpreter didn't");
        for (t, writes, open) in there {
            match self.differs(t, *writes, *open, s, memory) {
                None => return,
                Some(what) => wrong = what,
            }
        }
        let path: Vec<_> = self.states.iter().map(|(t, ..)| format!("{:x}", t.rip)).collect();
        panic!("{wrong}\nat {:x} after {}\nfrom {:x?}\ngenerated {:x?}", s.rip, path.join(" "), self.states[0].0, s);
    }

    fn differs(&self, t: &CpuState, writes: usize, open: u64, s: &CpuState, memory: &Memory) -> Option<String> {
        for (n, (a, b)) in t.gpr.iter().zip(&s.gpr).enumerate() {
            if a != b {
                return Some(format!("register {n}: {a:x} interpreted, {b:x} generated"));
            }
        }
        if (t.rflags ^ s.rflags) & !(open & rflags::ARITHMETIC) != 0 {
            return Some(format!("flags: {:x} interpreted, {:x} generated, {open:x} open", t.rflags, s.rflags));
        }
        for range in COMPARED {
            if let Some(at) = range.clone().find(|&at| t.fpu.0[at] != s.fpu.0[at]) {
                return Some(format!("byte {at} of the FXSAVE image: {:x} interpreted, {:x} generated", t.fpu.0[at], s.fpu.0[at]));
            }
        }
        let last: BTreeMap<u64, u8> = self.writes[..writes].iter().copied().collect();
        last.into_iter().find_map(|(at, value)| {
            let mut now = [0];
            (memory.read(at, &mut now) && now[0] != value)
                .then(|| format!("memory at {at:x}: {value:x} interpreted, {:x} generated", now[0]))
        })
    }
}

/// What an access answers that isn't made. The instruction doesn't count.
const NOTHING: Exception = Exception::protection(0);

impl Aside<'_, '_> {
    /// The bytes at `at`, one by one, since they may be in two pages.
    fn get(&mut self, s: &CpuState, at: u64, access: Access, into: &mut [u8]) -> Result<Vec<u64>, Exception> {
        let mut places = Vec::with_capacity(into.len());
        for (i, to) in into.iter_mut().enumerate() {
            let place = self.bus.translate(s, at.wrapping_add(i as u64), access)?;
            if !self.bus.memory.read(place, std::slice::from_mut(to)) {
                self.cut = true;
                return Err(NOTHING);
            }
            if let Some((_, value)) = self.writes.iter().rev().find(|(w, _)| *w == place) {
                *to = *value;
            }
            places.push(place);
        }
        Ok(places)
    }

    fn cut<T>(&mut self, answer: T) -> T {
        self.cut = true;
        answer
    }
}

impl Env for Aside<'_, '_> {
    fn fetch(&mut self, s: &CpuState, at: u64, into: &mut [u8; 15]) -> Result<usize, Exception> {
        self.bus.fetch(s, at, into)
    }
    fn read(&mut self, s: &CpuState, at: u64, by: By, into: &mut [u8]) -> Result<(), Exception> {
        self.get(s, at, Access { kind: Operation::Read, by }, into).map(|_| ())
    }
    fn write(&mut self, s: &CpuState, at: u64, by: By, from: &[u8]) -> Result<(), Exception> {
        let places = self.get(s, at, Access { kind: Operation::Write, by }, &mut vec![0; from.len()])?;
        self.writes.extend(places.into_iter().zip(from.iter().copied()));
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
        let places = self.get(s, at, Access { kind: Operation::Write, by }, &mut bytes[..size])?;
        if let Some(new) = f(u128::from_le_bytes(bytes)) {
            self.writes.extend(places.into_iter().zip(new.to_le_bytes()));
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
    fn cpuid(&mut self, leaf: u32, subleaf: u32) -> [u32; 4] {
        self.bus.cpuid(leaf, subleaf)
    }
    fn vector(&mut self, s: &mut CpuState, insn: &Insn, memory: Option<&mut [u8]>) -> Result<(), Exception> {
        self.bus.vector(s, insn, memory)
    }
}
