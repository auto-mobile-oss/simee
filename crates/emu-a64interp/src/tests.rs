//! Unit tests: small hand-assembled programs, run on a megabyte of memory. Each word has beside it
//! the instruction LLVM reads in it.

use std::collections::HashMap;
use std::vec;
use std::vec::Vec;

use emu_a64cpu::CpuState;

use crate::{Env, Mmu, Step, Tlbi, step};

mod atomics;
mod branches;
mod coverage;
mod exceptions;
mod fp;
mod integer;
mod memory;
mod mmu;
mod system;

/// Where a program is loaded, and the top of its stack.
pub(crate) const CODE: u64 = 0x1000;
pub(crate) const STACK: u64 = 0x8000;
const SIZE: usize = 0x10_0000;

/// Memory from address 0, and what is outside the CPU, recorded.
pub(crate) struct Ram {
    bytes: Vec<u8>,
    pub registers: HashMap<u16, u64>,
    pub tlbis: Vec<(Tlbi, bool)>,
    pub code: Vec<Option<u64>>,
}

impl Ram {
    fn new() -> Ram {
        Ram { bytes: vec![0; SIZE], registers: HashMap::new(), tlbis: Vec::new(), code: Vec::new() }
    }

    fn range(&self, address: u64, len: usize) -> Option<std::ops::Range<usize>> {
        let start = usize::try_from(address).ok()?;
        let end = start.checked_add(len)?;
        (end <= self.bytes.len()).then_some(start..end)
    }

    pub fn poke(&mut self, address: u64, value: u64) {
        assert!(self.write(address, &value.to_le_bytes()));
    }

    pub fn peek(&mut self, address: u64) -> u64 {
        let mut bytes = [0; 8];
        assert!(self.read(address, &mut bytes));
        u64::from_le_bytes(bytes)
    }
}

impl Env for Ram {
    fn read(&mut self, address: u64, into: &mut [u8]) -> bool {
        let Some(range) = self.range(address, into.len()) else { return false };
        into.copy_from_slice(&self.bytes[range]);
        true
    }

    fn write(&mut self, address: u64, from: &[u8]) -> bool {
        let Some(range) = self.range(address, from.len()) else { return false };
        self.bytes[range].copy_from_slice(from);
        true
    }

    fn compare_exchange(&mut self, address: u64, size: u8, current: u128, new: u128) -> Option<bool> {
        assert_eq!(address % u64::from(size), 0);
        let range = self.range(address, usize::from(size))?;
        let same = self.bytes[range.clone()] == current.to_le_bytes()[..usize::from(size)];
        if same {
            self.bytes[range].copy_from_slice(&new.to_le_bytes()[..usize::from(size)]);
        }
        Some(same)
    }

    fn read_register(&mut self, number: u16) -> Option<u64> {
        self.registers.get(&number).copied()
    }

    fn write_register(&mut self, number: u16, value: u64) -> bool {
        // The GIC's registers: `S3_0_C12_*`.
        let known = number >> 7 == emu_a64cpu::reg::number(3, 0, 12, 0, 0) >> 7;
        if known {
            self.registers.insert(number, value);
        }
        known
    }

    fn tlbi(&mut self, what: Tlbi, broadcast: bool) {
        self.tlbis.push((what, broadcast));
    }

    fn invalidate_code(&mut self, address: Option<u64>) {
        self.code.push(address);
    }
}

pub(crate) struct Machine {
    pub cpu: CpuState,
    pub mmu: Mmu,
    pub ram: Ram,
    /// What the last step came to.
    pub last: Step,
}

impl Machine {
    pub fn new(program: &[u32]) -> Machine {
        let mut cpu = CpuState::new(0);
        cpu.pc = CODE;
        cpu.sp_el1 = STACK;
        let mut machine = Machine { cpu, mmu: Mmu::new(), ram: Ram::new(), last: Step::Next };
        machine.load(CODE, program);
        machine
    }

    pub fn load(&mut self, at: u64, program: &[u32]) {
        for (i, word) in program.iter().enumerate() {
            assert!(self.ram.write(at + 4 * i as u64, &word.to_le_bytes()));
        }
    }

    /// Continues at EL0.
    pub fn el0(&mut self) {
        self.cpu.pstate.el = 0;
        self.cpu.pstate.sp_sel = false;
        self.cpu.sp_el0 = STACK;
    }

    pub fn step(&mut self) -> Step {
        self.last = step(&mut self.cpu, &mut self.mmu, &mut self.ram);
        self.last
    }

    /// Steps until something other than the next instruction.
    pub fn go(&mut self) {
        for _ in 0..10_000 {
            if self.step() != Step::Next {
                return;
            }
        }
        panic!("the program doesn't end: pc {:x}", self.cpu.pc);
    }

    /// The class and the low six bits (the fault status) of the exception that ended [`Machine::go`].
    pub fn syndrome(&self) -> Option<(u64, u64)> {
        match self.last {
            Step::Exception(e) => Some((u64::from(e.syndrome >> 26), u64::from(e.syndrome & 0x3f))),
            _ => None,
        }
    }
}

/// Runs a program to its `HVC`.
pub(crate) fn run(program: &[u32]) -> Machine {
    let mut machine = Machine::new(program);
    machine.go();
    assert!(matches!(machine.last, Step::Hypercall(_)), "{:?} at {:x}", machine.last, machine.cpu.pc);
    machine
}
