//! Unit tests: instructions as bytes, run through the decoder and [`step`] on a memory with planted faults.

use std::collections::{BTreeSet, HashMap};

use emu_x86cpu::{CpuState, Exception, Segment, cr0, cr4, efer, rflags, seg, vector};
use emu_x86dec::{Mode, Model, decode};

use crate::{By, Env, Flush, Insn, Random, Step, step};

mod arithmetic;
mod cpus;
mod delivery;
mod forms;
mod memory;
mod programs;
mod random;
mod results;
mod segments;
mod strings;
mod system;
mod tasks;
mod turns;
mod vectors;

/// Memory that is all there, [`Ram::fill`] until written, but for the bytes told to fault.
#[derive(Clone, Default)]
pub(crate) struct Ram {
    bytes: HashMap<u64, u8>,
    /// Bytes whose read is a page fault, and whose write is.
    pub no_read: BTreeSet<u64>,
    pub no_write: BTreeSet<u64>,
    /// Every byte an access touched, and whether it was written.
    pub touched: BTreeSet<(u64, bool)>,
    /// Whether string instructions may take many elements at once.
    pub plain: bool,
    /// How often one asked.
    pub asked: usize,
    /// The accesses in order: where, and how many bytes.
    pub accesses: Vec<(u64, usize)>,
    /// What memory holds that nobody wrote.
    pub fill: u8,
    /// The sizes of the locked updates.
    pub locked: Vec<usize>,
    /// What a port read answers, and what was written to ports.
    pub port: u32,
    pub ports: Vec<(u16, Vec<u8>)>,
    /// The CPU's part of an SSE, MMX or x87 instruction.
    pub operation: Option<Operation>,
    /// Who made each access.
    pub by: Vec<(u64, By)>,
    /// What was dropped from the TLB.
    pub flushes: Vec<Flush>,
    /// The machine's MSRs and CR8, and the counter.
    pub msrs: Vec<(u32, u64)>,
    pub cr8: u8,
    pub tsc: u64,
    /// The offsets the counter was given.
    pub offsets: Vec<u64>,
    /// What each random number is asked of, and is.
    pub random: std::collections::VecDeque<(Random, Option<u64>)>,
}

type Operation = fn(&mut CpuState, Option<&mut [u8]>) -> Result<(), Exception>;

impl PartialEq for Ram {
    fn eq(&self, other: &Ram) -> bool {
        let value = |ram: &Ram, at| ram.bytes.get(at).copied().unwrap_or(ram.fill);
        self.bytes.keys().chain(other.bytes.keys()).all(|at| value(self, at) == value(other, at))
    }
}

impl std::fmt::Debug for Ram {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let sorted: std::collections::BTreeMap<_, _> = self.bytes.iter().filter(|(_, b)| **b != 0).collect();
        write!(f, "{sorted:x?}")
    }
}

impl Ram {
    fn check(&mut self, at: u64, len: usize, write: bool) -> Result<(), Exception> {
        self.accesses.push((at, len));
        assert!(self.accesses.len() < 1 << 20, "this never ends");
        // An access that goes on at 0 is two (`Env`).
        assert!(at.checked_add(len as u64 - 1).is_some(), "{len} bytes at {at:x} wrap");
        for i in 0..len as u64 {
            let byte = at.wrapping_add(i);
            self.touched.insert((byte, write));
            if if write { &self.no_write } else { &self.no_read }.contains(&byte) {
                return Err(Exception::page_fault(if write { 2 } else { 0 }, byte));
            }
        }
        Ok(())
    }

    pub fn peek(&self, at: u64, size: usize) -> u64 {
        (0..size as u64).rev().fold(0, |all, i| all << 8 | u64::from(self.bytes.get(&at.wrapping_add(i)).copied().unwrap_or(self.fill)))
    }

    pub fn poke(&mut self, at: u64, bytes: &[u8]) {
        self.bytes.extend((0..).map(|i| at.wrapping_add(i)).zip(bytes.iter().copied()));
    }
}

impl Env for Ram {
    fn fetch(&mut self, _: &CpuState, at: u64, into: &mut [u8; 15]) -> Result<usize, Exception> {
        for (i, byte) in into.iter_mut().enumerate() {
            *byte = self.peek(at.wrapping_add(i as u64), 1) as u8;
        }
        Ok(15)
    }
    fn read(&mut self, _: &CpuState, at: u64, by: By, into: &mut [u8]) -> Result<(), Exception> {
        self.by.push((at, by));
        self.check(at, into.len(), false)?;
        for (i, byte) in into.iter_mut().enumerate() {
            *byte = self.peek(at.wrapping_add(i as u64), 1) as u8;
        }
        Ok(())
    }
    fn write(&mut self, _: &CpuState, at: u64, by: By, from: &[u8]) -> Result<(), Exception> {
        self.by.push((at, by));
        self.check(at, from.len(), true)?;
        self.poke(at, from);
        Ok(())
    }
    fn update(
        &mut self,
        _: &CpuState,
        at: u64,
        by: By,
        size: usize,
        locked: bool,
        f: &mut dyn FnMut(u128) -> Option<u128>,
    ) -> Result<(), Exception> {
        self.by.push((at, by));
        self.check(at, size, true)?;
        if locked {
            self.locked.push(size);
        }
        let mut bytes = [0; 16];
        for (i, byte) in bytes[..size].iter_mut().enumerate() {
            *byte = self.peek(at.wrapping_add(i as u64), 1) as u8;
        }
        let old = u128::from_le_bytes(bytes);
        // Another CPU got in between, once: what the first run leaves behind mustn't count.
        f(!old);
        if let Some(new) = f(old) {
            self.poke(at, &new.to_le_bytes()[..size]);
        }
        Ok(())
    }
    fn plain(&mut self, _: &CpuState, _: u64, _: bool) -> bool {
        self.asked += 1;
        self.plain
    }
    fn port_read(&mut self, _: u16, into: &mut [u8]) {
        into.copy_from_slice(&self.port.to_le_bytes()[..into.len()]);
    }
    fn port_write(&mut self, port: u16, from: &[u8]) {
        self.ports.push((port, from.to_vec()));
    }
    fn msr_read(&mut self, msr: u32) -> Result<u64, Exception> {
        self.msrs.iter().rev().find(|(n, _)| *n == msr).map(|(_, value)| *value).ok_or(Exception::protection(0))
    }
    fn msr_write(&mut self, msr: u32, value: u64) -> Result<(), Exception> {
        self.msrs.push((msr, value));
        Ok(())
    }
    fn cr8(&mut self) -> u8 {
        self.cr8
    }
    fn set_cr8(&mut self, value: u8) {
        self.cr8 = value;
    }
    fn flush(&mut self, _: &CpuState, what: Flush) {
        self.flushes.push(what);
    }
    fn tsc(&mut self) -> u64 {
        self.tsc
    }
    fn set_tsc_offset(&mut self, offset: u64) {
        self.offsets.push(offset);
    }
    fn random(&mut self, from: Random) -> Option<u64> {
        let (of, number) = self.random.pop_front().expect("a number that the test has");
        assert_eq!(from, of);
        number
    }
    fn cpuid(&mut self, leaf: u32, subleaf: u32) -> [u32; 4] {
        emu_x86cpu::CpuModel::android(39, None).cpuid(leaf, subleaf, 0, 1)
    }
    fn vector(&mut self, s: &mut CpuState, insn: &Insn, memory: Option<&mut [u8]>) -> Result<(), Exception> {
        self.operation.unwrap_or_else(|| panic!("{:?} isn't run in plain Rust", insn.form()))(s, memory)
    }
}

pub(crate) const CODE: u64 = 0x1000;
pub(crate) const STACK: u64 = 0x8000;
pub(crate) const DATA: u64 = 0x4000;

/// A state running code of this mode at CPL 0, with flat segments.
pub(crate) fn state(mode: Mode) -> CpuState {
    let mut s = CpuState::reset(true);
    s.rip = CODE;
    s.gpr = [0; 16];
    s.gpr[4] = STACK;
    // Present, writable data; 32-bit where it isn't real mode.
    let flat = Segment { selector: 0x10, attrs: 0xc093, limit: u32::MAX, base: 0 };
    match mode {
        Mode::Bits16 => s.seg = [Segment { selector: 0, attrs: 0x93, limit: 0xffff, base: 0 }; 6],
        Mode::Bits32 => {
            s.cr0 |= cr0::PE;
            s.seg = [flat; 6];
            s.seg[seg::CS] = Segment { selector: 8, attrs: 0xc09b, ..flat };
        }
        Mode::Bits64 => {
            s.cr0 |= cr0::PE | cr0::PG;
            s.cr4 |= cr4::PAE;
            s.msr.efer |= efer::LME | efer::LMA;
            s.seg = [flat; 6];
            s.seg[seg::CS] = Segment { selector: 8, attrs: 0xa09b, ..flat };
        }
    }
    s
}

pub(crate) fn long() -> CpuState {
    state(Mode::Bits64)
}

/// The same at CPL 3.
pub(crate) fn user(mut s: CpuState) -> CpuState {
    for segment in &mut s.seg {
        segment.attrs |= 3 << 5;
    }
    s
}

pub(crate) fn mode_of(s: &CpuState) -> Mode {
    use emu_x86cpu::CodeSize;
    match s.code_size() {
        CodeSize::Bits16 => Mode::Bits16,
        CodeSize::Bits32 => Mode::Bits32,
        CodeSize::Bits64 => Mode::Bits64,
    }
}

pub(crate) fn insn(s: &CpuState, bytes: &[u8]) -> Insn {
    decode(&Model::ANDROID_ALL, mode_of(s), bytes, s.rip).unwrap_or_else(|e| panic!("{bytes:02x?}: {e:?}"))
}

/// Decodes and runs one instruction at RIP.
pub(crate) fn run(s: &mut CpuState, ram: &mut Ram, bytes: &[u8]) -> Result<Step, Exception> {
    let insn = insn(s, bytes);
    step(s, ram, &insn)
}

/// Runs one instruction that has to work, and moves on to the next one.
pub(crate) fn ok(s: &mut CpuState, ram: &mut Ram, bytes: &[u8]) {
    let next = s.rip + bytes.len() as u64;
    assert_eq!(run(s, ram, bytes), Ok(Step::Next), "{bytes:02x?}");
    assert_eq!(s.rip, next, "{bytes:02x?}");
}

/// The state after one instruction without memory, from these values of RAX, RCX and RDX.
pub(crate) fn after(bytes: &[u8], gpr: [u64; 3], flags: u64) -> CpuState {
    let mut s = long();
    s.gpr[..3].copy_from_slice(&gpr);
    s.rflags = rflags::ONE | flags;
    ok(&mut s, &mut Ram::default(), bytes);
    s
}

/// The vector of a fault that leaves everything as it was.
pub(crate) fn fault(s: &CpuState, ram: &Ram, bytes: &[u8]) -> Exception {
    let (mut s2, mut ram2) = (s.clone(), ram.clone());
    let error = run(&mut s2, &mut ram2, bytes).expect_err("a fault");
    assert_eq!((&s2, &ram2), (s, ram), "{bytes:02x?} changed something before {error:?}");
    error
}

#[test]
fn a_page_fault_names_its_byte() {
    let mut ram = Ram::default();
    ram.no_read.insert(DATA + 3);
    let mut s = long();
    s.gpr[3] = DATA;
    // mov rax, [rbx]
    let e = fault(&s, &ram, &[0x48, 0x8b, 0x03]);
    assert_eq!((e.vector, e.address), (vector::PF, Some(DATA + 3)));
}
