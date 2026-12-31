//! Guest instructions a second: kernel-like programs on the interpreter, with the MMU on and 4 KiB
//! pages, as the kernel of an Android guest runs (loads and stores, branches and calls, atomics,
//! system registers, TLB maintenance, system calls from EL0 and the exception entry and exit around
//! them).
//!
//! `programs.rs` is assembled from `ips/*.S` by `scripts/a64-ips-asm.py`. Two things run here:
//!
//! - Always: each program for a few hundred iterations, checked against the instructions it took
//!   and a hash of every register and all of RAM at the end, which fixes what the interpreter
//!   computes. A faster interpreter gives the same numbers.
//! - `--ignored`, on a quiet host and in release, the measurement:
//!   `cargo test --release -p simee-emu-a64interp --test ips -- --ignored --nocapture`.
//!   `SIMEE_IPS_ONLY` names the one program to run, `SIMEE_IPS_ROUNDS` (default 5) and `SIMEE_IPS_STEPS` (guest instructions a round, default
//!   5 million) change its size. Each line is `ips <program> <median million instructions a second> <best>`.

use std::time::Instant;

use emu_a64cpu::{CpuState, sctlr};
use simee_emu_a64interp::{Env, Mmu, Step, Tlbi, step};

#[path = "ips/programs.rs"]
#[allow(dead_code)]
mod programs;

const RAM: usize = 32 << 20;
/// Where RAM is in the kernel's half of the address space.
const LINEAR: u64 = 0xffff_ff80_0000_0000;
const CODE: u64 = 0x1_0000;
const VECTORS: u64 = 0x2_0000;
const STACK: u64 = 0x8000;
const DATA: u64 = 0x40_0000;
/// Pages of the chain `chase` follows, from `CHAIN`.
const CHAIN: u64 = 0x100_0000;
const CHAIN_PAGES: u64 = 4096;
const TABLES: u64 = 0x10_0000;

struct Ram {
    bytes: Vec<u8>,
    counter: u64,
    tlbis: u64,
}

impl Env for Ram {
    // As a board's memory does: the sizes of the integers are single copies.
    #[inline]
    fn read(&mut self, address: u64, into: &mut [u8]) -> bool {
        let Ok(start) = usize::try_from(address) else { return false };
        let Some(from) = start.checked_add(into.len()).and_then(|end| self.bytes.get(start..end)) else { return false };
        match into.len() {
            4 => into.copy_from_slice(&u32::from_le_bytes(from.try_into().unwrap()).to_le_bytes()),
            8 => into.copy_from_slice(&u64::from_le_bytes(from.try_into().unwrap()).to_le_bytes()),
            _ => into.copy_from_slice(from),
        }
        true
    }

    #[inline]
    fn write(&mut self, address: u64, from: &[u8]) -> bool {
        let Ok(start) = usize::try_from(address) else { return false };
        let Some(into) = start.checked_add(from.len()).and_then(|end| self.bytes.get_mut(start..end)) else { return false };
        match from.len() {
            4 => into.copy_from_slice(&u32::from_le_bytes(from.try_into().unwrap()).to_le_bytes()),
            8 => into.copy_from_slice(&u64::from_le_bytes(from.try_into().unwrap()).to_le_bytes()),
            _ => into.copy_from_slice(from),
        }
        true
    }

    fn compare_exchange(&mut self, address: u64, size: u8, current: u128, new: u128) -> Option<bool> {
        let start = usize::try_from(address).ok()?;
        let size = usize::from(size);
        let held = self.bytes.get_mut(start..start.checked_add(size)?)?;
        let same = held == &current.to_le_bytes()[..size];
        if same {
            held.copy_from_slice(&new.to_le_bytes()[..size]);
        }
        Some(same)
    }

    fn read_register(&mut self, _number: u16) -> Option<u64> {
        self.counter += 1000;
        Some(self.counter)
    }

    fn write_register(&mut self, _number: u16, _value: u64) -> bool {
        false
    }

    fn tlbi(&mut self, _what: Tlbi, _broadcast: bool) {
        self.tlbis += 1;
    }
}

impl Ram {
    fn put(&mut self, at: u64, value: u64) {
        self.bytes[at as usize..at as usize + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn words(&mut self, at: u64, words: &[u32]) {
        for (i, word) in words.iter().enumerate() {
            self.bytes[at as usize + 4 * i..][..4].copy_from_slice(&word.to_le_bytes());
        }
    }

    /// A kernel's tables: the first 32 MiB of RAM in 4 KiB pages at the same addresses in both halves
    /// (39-bit addresses, so three levels), writable and executable at EL1.
    fn tables(&mut self) {
        let (l1, l2) = (TABLES, TABLES + 0x1000);
        self.put(l1, l2 | 3);
        for table in 0..(RAM as u64 >> 21) {
            let l3 = TABLES + 0x2000 + table * 0x1000;
            self.put(l2 + 8 * table, l3 | 3);
            for page in 0..512 {
                let address = (table * 512 + page) << 12;
                // Valid, a page, AttrIndx 0, inner shareable, the access flag; EL1 only, but the
                // program's own pages are read-only and open to EL0 (a page that EL0 may write is
                // never executable at EL1).
                let user = if address == CODE { (1 << 6) | (1 << 7) } else { 0 };
                self.put(l3 + 8 * page, address | 3 | (3 << 8) | (1 << 10) | user);
            }
        }
    }
}

/// How a program starts.
struct Workload {
    name: &'static str,
    program: &'static [u32],
    /// Iterations of its loop for the checked run.
    checked: u64,
    /// Fills RAM and the registers.
    setup: fn(&mut Ram, &mut CpuState),
}

fn nothing(_: &mut Ram, _: &mut CpuState) {}

/// 64-byte nodes in a ring, each with a word.
fn mix(ram: &mut Ram, cpu: &mut CpuState) {
    for k in 0..64u64 {
        let node = DATA + 64 * k;
        ram.put(node, LINEAR + DATA + 64 * ((k + 1) % 64));
        ram.put(node + 8, k.wrapping_mul(0x9e37_79b9) & 0xffff_ffff);
    }
    cpu.x[0] = LINEAR + DATA;
}

/// A single cycle through every page of the chain.
fn chase(ram: &mut Ram, cpu: &mut CpuState) {
    for page in 0..CHAIN_PAGES {
        let next = (page * 2579 + 1) % CHAIN_PAGES;
        ram.put(CHAIN + 4096 * page, LINEAR + CHAIN + 4096 * next);
        ram.put(CHAIN + 4096 * page + 8, page);
    }
    cpu.x[0] = LINEAR + CHAIN;
}

/// The same chain with the pages of the chain's 16 MiB mapped as 2 MiB blocks.
fn chase_blocks(ram: &mut Ram, cpu: &mut CpuState) {
    chase(ram, cpu);
    for table in (CHAIN >> 21)..(RAM as u64 >> 21) {
        // Valid, a block, AttrIndx 0, inner shareable, the access flag.
        ram.put(TABLES + 0x1000 + 8 * table, (table << 21) | 1 | (3 << 8) | (1 << 10));
    }
}

/// A user program at EL0 in the lower half, and the handler in the vector.
fn svc(ram: &mut Ram, cpu: &mut CpuState) {
    ram.words(VECTORS + 0x400, programs::SVC_VECTOR);
    cpu.pc = CODE;
    cpu.pstate.el = 0;
    cpu.pstate.sp_sel = false;
}

fn copy(ram: &mut Ram, _: &mut CpuState) {
    for i in 0..0x1_0000 / 8 {
        ram.put(DATA + 8 * i, i.wrapping_mul(0x0123_4567_89ab_cdef));
    }
}

const WORKLOADS: &[Workload] = &[
    Workload { name: "alu", program: programs::ALU, checked: 500, setup: nothing },
    Workload { name: "copy", program: programs::COPY, checked: 2, setup: copy },
    Workload { name: "copyq", program: programs::COPYQ, checked: 2, setup: copy },
    Workload { name: "chase", program: programs::CHASE, checked: 5000, setup: chase },
    Workload { name: "chaseb", program: programs::CHASE, checked: 5000, setup: chase_blocks },
    Workload { name: "call", program: programs::CALL, checked: 500, setup: nothing },
    Workload { name: "atomic", program: programs::ATOMIC, checked: 500, setup: nothing },
    Workload { name: "sysreg", program: programs::SYSREG, checked: 500, setup: nothing },
    Workload { name: "tlbi", program: programs::TLBI, checked: 500, setup: nothing },
    Workload { name: "svc", program: programs::SVC_USER, checked: 200, setup: svc },
    Workload { name: "mix", program: programs::MIX, checked: 100, setup: mix },
];

struct Machine {
    cpu: CpuState,
    mmu: Mmu,
    ram: Ram,
    /// Whether the program takes exceptions on purpose.
    expected: bool,
}

impl Machine {
    fn new(w: &Workload, iterations: u64) -> Machine {
        let mut ram = Ram { bytes: vec![0; RAM], counter: 0, tlbis: 0 };
        ram.tables();
        ram.words(CODE, w.program);
        let mut cpu = CpuState::new(0);
        cpu.pc = LINEAR + CODE;
        cpu.sp_el1 = LINEAR + STACK;
        cpu.sys.sctlr = sctlr::RESET | sctlr::M;
        // T0SZ and T1SZ 25, 4 KiB granules, 40-bit output addresses, one set of tables for both halves.
        cpu.sys.tcr = 25 | (25 << 16) | (2 << 32);
        cpu.sys.ttbr0 = TABLES;
        cpu.sys.ttbr1 = TABLES;
        cpu.sys.mair = 0xff;
        cpu.sys.vbar = LINEAR + VECTORS;
        cpu.sys.cpacr = 3 << 20;
        cpu.x[19] = iterations;
        cpu.x[20] = LINEAR + DATA;
        (w.setup)(&mut ram, &mut cpu);
        Machine { cpu, mmu: Mmu::new(), ram, expected: w.name == "svc" }
    }

    /// Runs to the `HVC` that ends a program, and says how many instructions it took.
    fn run(&mut self) -> u64 {
        let mut steps = 0;
        loop {
            steps += 1;
            assert!(steps < 1 << 26, "no end: pc {:#x}", self.cpu.pc);
            match step(&mut self.cpu, &mut self.mmu, &mut self.ram) {
                Step::Next => {}
                Step::Exception(e) => assert!(self.expected, "exception {:#x} at {:#x} (vector entry {:#x})", e.syndrome, self.cpu.sys.elr, self.cpu.pc),
                Step::Hypercall(_) => return steps,
                other => panic!("{other:?} at {:#x} after {steps}", self.cpu.pc),
            }
        }
    }

    /// FNV-1a over what a program leaves: the registers and all of RAM.
    fn hash(&self) -> u64 {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        let mut mix = |word: u64| {
            hash = (hash ^ word).wrapping_mul(0x0100_0000_01b3);
        };
        self.cpu.x.iter().for_each(|&x| mix(x));
        mix(self.cpu.pc);
        mix(self.cpu.sp_el0);
        mix(self.cpu.sp_el1);
        mix(u64::from(self.cpu.pstate.nzcv));
        mix(self.cpu.sys.tpidr_el1);
        mix(self.cpu.sys.elr);
        mix(self.cpu.sys.esr);
        self.cpu.fp.v.iter().for_each(|&v| {
            mix(v as u64);
            mix((v >> 64) as u64);
        });
        self.ram.bytes.chunks_exact(8).for_each(|c| mix(u64::from_le_bytes(c.try_into().unwrap())));
        hash
    }
}

/// What each program takes and leaves for the checked run, from the first interpreter: `(name, instructions, hash)`.
const CHECKED: &[(&str, u64, u64)] = &[
    ("alu", 7501, 0x253ee2dc3496d4f4),
    ("copy", 20492, 0x2cafa745f9152568),
    ("copyq", 12300, 0x1cd33ff00ebbf4f4),
    ("chase", 30001, 0x2f3c26af2d066aa1),
    ("chaseb", 30001, 0x091f54ad219f5861),
    ("call", 8001, 0x8c6df5bc8217cf11),
    ("atomic", 9507, 0xd94e1972169a621a),
    ("sysreg", 10001, 0xc8fae1ff9024771e),
    ("tlbi", 39502, 0xd490b06ac7c943e7),
    ("svc", 11432, 0xee6007e035796cf0),
    ("mix", 8928, 0x8a47dce556382b95),
];

#[test]
fn programs_do_what_they_did() {
    let mut seen = Vec::new();
    for w in WORKLOADS {
        let mut machine = Machine::new(w, w.checked);
        let steps = machine.run();
        seen.push((w.name, steps, machine.hash()));
    }
    if std::env::var_os("SIMEE_IPS_PRINT").is_some() {
        for (name, steps, hash) in &seen {
            println!("    (\"{name}\", {steps}, {hash:#018x}),");
        }
    }
    assert_eq!(seen, CHECKED, "run with SIMEE_IPS_PRINT=1 to see the new values, if the change is meant to alter them");
}

fn number(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

#[test]
#[ignore = "a measurement, for a quiet host: run it in release"]
fn instructions_a_second() {
    let rounds = number("SIMEE_IPS_ROUNDS", 5) as usize;
    let target = number("SIMEE_IPS_STEPS", 5_000_000);
    let mut total = Vec::new();
    let only = std::env::var("SIMEE_IPS_ONLY").ok();
    for w in WORKLOADS.iter().filter(|w| only.as_deref().is_none_or(|name| name == w.name)) {
        // Iterations that make about `target` instructions, from a short run.
        let probe = Machine::new(w, 100).run();
        let iterations = (target * 100 / probe).max(1);
        let mut rates = Vec::new();
        for _ in 0..rounds {
            let mut machine = Machine::new(w, iterations);
            let start = Instant::now();
            let steps = machine.run();
            rates.push(steps as f64 / start.elapsed().as_secs_f64() / 1e6);
        }
        rates.sort_by(f64::total_cmp);
        let median = rates[rates.len() / 2];
        println!("ips {} {median:.1} {:.1}", w.name, rates[rates.len() - 1]);
        total.push(median);
    }
    // The harmonic mean: the rate of the programs run one after another for equal instructions.
    let harmonic = total.len() as f64 / total.iter().map(|m| 1.0 / m).sum::<f64>();
    println!("ips all {harmonic:.1}");
}
