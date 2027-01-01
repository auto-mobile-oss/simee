//! The translator (`emu-a64run`) as an `Executor`, on the corpora the interpreter is held to: every
//! group of integer, floating point, SIMD and crypto forms, and the accesses memory refuses,
//! against the interpreter and against the host's CPU.
//!
//! Each case runs twice and the second run counts: the first fills the translator's TLB, so that
//! loads and stores are translated code and not a miss the interpreter takes.
//!
//! `A64DIFF_ROUNDS` sets the runs for each group (default 20 here, at most [`MOST_ROUNDS`]: every
//! case runs twice and makes its block anew, and the nightly's rounds are for the interpreter).
#![cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
#![allow(unsafe_code)]

mod common;

use std::sync::Arc;

use common::executor::Host;
use common::host_has;
use emu_a64cpu::{CpuState, class};
use emu_a64dec::{Feature, decode};
use emu_a64gen::{Features, Mode};
use emu_a64interp::{Env, Mmu, Step};
use emu_a64interp::{Tlbi, Vector};
use emu_a64run::Translator;
use emu_hvf::{GuestRam, RamRange};
use simee_emu_a64diff::corpus::{Report, compare_all, faults, fp, stack};
use simee_emu_a64diff::flow;
use simee_emu_a64diff::system::run::{Machine as SystemMachine, Plant, Reached, Slice};
use simee_emu_a64diff::system::scenario::{Group, compare, generate, shrink};
use simee_emu_a64diff::{
    Access, BASE, CODE, DATA, Executor, Flow, Image, Interpreter, MEMORY, Outcome, Random, Run, State, TABLE, refusal, run_of,
};

const RAM: u64 = 4 << 20;
const MOST_ROUNDS: u64 = 200;

struct Machine(Arc<GuestRam>);

impl Env for Machine {
    fn read(&mut self, address: u64, into: &mut [u8]) -> bool {
        self.0.read(address, into).is_ok()
    }

    fn write(&mut self, address: u64, from: &[u8]) -> bool {
        self.0.write(address, from).is_ok()
    }

    fn compare_exchange(&mut self, address: u64, size: u8, current: u128, new: u128) -> Option<bool> {
        self.0.compare_exchange(address, size, current, new)
    }

    fn read_register(&mut self, _: u16) -> Option<u64> {
        None
    }

    fn write_register(&mut self, _: u16, _: u64) -> bool {
        false
    }
}

struct Translated {
    translator: Translator,
    machine: Machine,
    mmu: Box<Mmu>,
    /// The page permissions the tables say.
    access: Vec<Access>,
    /// What a program's run answers with: the first, which makes the blocks, links them and
    /// fills the TLB, or the second, on what the first left.
    second: bool,
}

impl Translated {
    /// One whose runs of a program are the first, from an empty cache and TLB.
    fn first() -> Translated {
        Translated { second: false, ..Translated::new() }
    }

    fn new() -> Translated {
        let ram = Arc::new(GuestRam::new(0, RAM).expect("guest RAM"));
        let mut translator = Translator::new().expect("a translator");
        translator.map(0, Arc::new(RamRange::new(ram.clone(), 0, RAM as usize).expect("all of it")));
        Translated { translator, machine: Machine(ram), mmu: Box::new(Mmu::new()), access: Vec::new(), second: true }
    }

    /// The tables `Guest::paged` answers with, in memory.
    fn tables(&mut self, access: &[Access]) {
        let ram = &self.machine.0;
        let entry = |at: u64, value: u64| ram.write(at, &value.to_le_bytes()).expect("in RAM");
        entry(TABLE, (TABLE + 0x1000) | 3);
        entry(TABLE + 0x1000, (TABLE + 0x2000) | 3);
        for page in 0..512u64 {
            let data = page.checked_sub(DATA / 0x1000).and_then(|i| access.get(i as usize));
            let permissions = match data {
                None if page == CODE / 0x1000 => Some(0x40),
                None | Some(Access::Nothing) => None,
                Some(Access::ReadWrite) => Some(0x40),
                Some(Access::ReadOnly) => Some(0xc0),
            };
            entry(TABLE + 0x2000 + 8 * page, permissions.map_or(0, |bits| (page * 0x1000) | 0x403 | bits));
        }
        self.access = access.to_vec();
        self.translator.flush_tlb();
        *self.mmu = Mmu::new();
    }

    fn once(&mut self, steps: usize, state: &State, image: &Image) -> (Run, Vec<u8>) {
        let window = image.window.clone();
        let at = DATA + window.start as u64;
        self.machine.0.write(at, &image.bytes[window.clone()]).expect("in RAM");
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
        cpu.sys.tcr = 25 | (1 << 23);
        cpu.sys.ttbr0 = TABLE;
        cpu.sys.mair = 0xff;
        cpu.sys.sctlr |= 1 | (1 << 14) | (1 << 26);
        cpu.sys.cpacr = 3 << 20;
        let mut outcome = Outcome::Done;
        let mut ran = 0;
        while ran < steps as u64 {
            let came = self.translator.run(&mut cpu, &mut self.mmu, &mut self.machine, None, steps as u64 - ran);
            ran += came.instructions;
            match came.step {
                Step::Next => {}
                Step::Exception(e) => {
                    outcome = match (e.syndrome >> 26) as u8 {
                        0 => Outcome::Undefined,
                        c if u32::from(c) == class::DATA_ABORT_LOWER => {
                            Outcome::Fault { address: e.address.unwrap_or(0), write: e.syndrome & (1 << 6) != 0, why: refusal(e.syndrome) }
                        }
                        c => Outcome::Trap { class: c, iss: e.syndrome & 0x00ff_ffff },
                    };
                    break;
                }
                other => panic!("{other:?}"),
            }
        }
        let mut memory = image.bytes.clone();
        self.machine.0.read(at, &mut memory[window]).expect("in RAM");
        let mut after = state.clone();
        after.x.copy_from_slice(&cpu.x[..8]);
        after.sp = cpu.sp_el0;
        after.v = cpu.fp.v;
        after.fpcr = cpu.fp.fpcr;
        after.fpsr = cpu.fp.fpsr;
        after.nzcv = u64::from(cpu.pstate.nzcv) << 28;
        (Run { outcome, state: after, end: Some((cpu.pc, cpu.x[30])) }, memory)
    }
}

impl Executor for Translated {
    fn name(&self) -> String {
        if self.second { "translator".into() } else { "translator, first run".into() }
    }

    fn run(&mut self, words: &[u32], state: &State, image: &mut Image) -> Run {
        self.run_flow(words, words.len(), state, image)
    }
}

impl Flow for Translated {
    fn run_flow(&mut self, words: &[u32], steps: usize, state: &State, image: &mut Image) -> Run {
        assert_eq!(image.bytes.len(), MEMORY);
        if self.access != image.access {
            self.tables(&image.access);
        }
        for (i, word) in words.iter().enumerate() {
            self.machine.0.write(CODE + 4 * i as u64, &word.to_le_bytes()).expect("in RAM");
        }
        // Whatever the last program left: the first run of this one makes its blocks, links them
        // and misses in the TLB.
        self.translator.code_changed(None);
        let (mut run, mut memory) = self.once(steps, state, image);
        if self.second {
            (run, memory) = self.once(steps, state, image);
        }
        image.bytes = memory;
        run
    }
}

/// Most of what ran was translated code, not the interpreter behind it.
fn translated_most(report: &Report, translated: &Translated) {
    let stats = translated.translator.stats();
    println!("{} groups, {} cases; {stats:?}\n{}", report.groups, report.compared, translated.translator.report());
    assert!(stats.translated > stats.interpreted, "{stats:?}");
}

/// What a program test has to have reached, or it says little: translated code, blocks made,
/// TLB misses, and the interpreter taking what the translator leaves it.
fn reached(translated: &Translated, what: &str) {
    let stats = translated.translator.stats();
    println!("{what}: {stats:?}\n{}", translated.translator.report());
    assert!(stats.translated > stats.interpreted, "{stats:?}");
    assert!(stats.misses > 100, "{what}: {} TLB misses, too few programs fill one: {stats:?}", stats.misses);
    assert!(stats.left > 100, "{what}: {} exits for an instruction the translator doesn't, too few: {stats:?}", stats.left);
    assert!(stats.blocks > 1000, "{what}: {} blocks: {stats:?}", stats.blocks);
}

/// Programs of branches of every kind, forward and back, run for as many steps as a random budget:
/// blocks that end, link, loop and are cut in the middle by the budget. The first run of each
/// program, from an empty cache and TLB, is the one that makes and links the blocks.
#[test]
fn branching_programs_are_what_the_interpreter_does_on_their_first_run() {
    let (seed, rounds) = run_of("translator, branching programs, first run", 300);
    let mut translated = Translated::first();
    flow::compare_flows(&mut Interpreter::new(), &mut translated, seed, rounds.min(20_000)).assert_clean(seed, rounds);
    reached(&translated, "first run");
}

/// The same, each program's second run: what is left of the first, linked and filled.
#[test]
fn branching_programs_are_what_the_interpreter_does_when_warm() {
    let (seed, rounds) = run_of("translator, branching programs, second run", 300);
    let mut translated = Translated::new();
    flow::compare_flows(&mut Interpreter::new(), &mut translated, seed, rounds.min(20_000)).assert_clean(seed, rounds);
    reached(&translated, "second run");
}

#[test]
fn every_form_is_what_the_interpreter_does() {
    let (seed, rounds) = run_of("translator", 20);
    let rounds = rounds.min(MOST_ROUNDS);
    let mut translated = Translated::new();
    let report = compare_all(&mut Interpreter::new(), &mut translated, seed, rounds, &|_| true);
    report.assert_clean(seed, rounds);
    translated_most(&report, &translated);
}

#[test]
fn every_form_is_what_the_host_does() {
    let (seed, rounds) = run_of("translator against the host", 20);
    let rounds = rounds.min(MOST_ROUNDS);
    let mut translated = Translated::new();
    let report = compare_all(&mut Host::new(), &mut translated, seed, rounds, &host_has);
    report.assert_clean(seed, rounds);
    translated_most(&report, &translated);
}

#[test]
fn refused_accesses_are_what_the_interpreter_does() {
    let (seed, rounds) = run_of("translator, refused accesses", 10);
    let rounds = rounds.min(MOST_ROUNDS / 4);
    let mut translated = Translated::new();
    let report = faults::compare_all(&mut Interpreter::new(), &mut translated, seed, rounds, &|_| true);
    report.assert_clean(seed, rounds);
    let report = stack::compare_all(&mut Interpreter::new(), &mut translated, seed, rounds, &|_| true);
    report.assert_clean(seed, rounds);
}

/// Floating point and SIMD words go to the host's CPU as the guest wrote them, so one the decoder
/// takes and this CPU refuses would end the emulator with SIGILL. Random words of that space that
/// the generator takes, each run on the host.
#[test]
fn the_host_refuses_nothing_that_is_copied() {
    let (seed, _) = run_of("copied words", 1);
    let host: Features = [
        Feature::Simd,
        Feature::Fp16,
        Feature::Aes,
        Feature::Pmull,
        Feature::Sha1,
        Feature::Sha256,
        Feature::Sha512,
        Feature::Sha3,
        Feature::Sm3,
        Feature::Sm4,
        Feature::Rdm,
        Feature::DotProd,
        Feature::Fhm,
        Feature::Fcma,
        Feature::Jscvt,
        Feature::Frintts,
        Feature::I8mm,
        Feature::Bf16,
    ]
    .into_iter()
    .filter(|&feature| host_has(feature))
    .fold(Features::NONE, Features::with);
    let mode = Mode { view: 0, memory: true, check_sp: false, host, el0_zva: false, el0_cache: false };
    let gate = emu_a64gen::gate();
    let mut random = Random(seed);
    let mut cpu = Host::new();
    let image = Image::new(vec![0; MEMORY]);
    let (mut ran, mut refused) = (0, Vec::new());
    for i in 0..3_000_000 {
        let raw = random.next() as u32;
        // Data processing has bits 27:25 = 111; loads and stores of vectors 27 and 26, not 25.
        let raw = if i % 4 == 0 { (raw | 0x0c00_0000) & !0x0200_0000 } else { raw | 0x0e00_0000 };
        // The harness loads X0 to X7 alone.
        let Some(word) = fp::fitted(raw) else { continue };
        let Some(insn) = decode(word) else { continue };
        if !fp::compared(&insn) || emu_a64gen::block(CODE, &[word], mode, 4096, &gate).is_none() {
            continue;
        }
        // One in eight: the others say nothing new and each costs the memory's copy.
        if i % 8 >= 2 {
            continue;
        }
        let mut state = State::new();
        state.x[1] = DATA + BASE as u64;
        state.x[2] = random.below(256);
        ran += 1;
        if cpu.run(&[word], &state, &mut image.clone()).outcome == Outcome::Undefined {
            refused.push(format!("{word:#010x} {insn:?}"));
        }
    }
    println!("A64DIFF_SEED={seed}: {ran} copied words ran on the host");
    assert!(ran > 20_000, "{ran}");
    assert!(refused.is_empty(), "A64DIFF_SEED={seed}: {} refused, first:\n{}", refused.len(), refused[..refused.len().min(40)].join("\n"));
}

/// The memory as the CPU's `Env`, noting what the instructions ask of other vCPUs.
struct Bus<'a> {
    ram: &'a GuestRam,
    tlbi: Vec<Tlbi>,
    code: Vec<Option<u64>>,
}

impl Env for Bus<'_> {
    fn read(&mut self, address: u64, into: &mut [u8]) -> bool {
        self.ram.read(address, into).is_ok()
    }

    fn write(&mut self, address: u64, from: &[u8]) -> bool {
        self.ram.write(address, from).is_ok()
    }

    fn compare_exchange(&mut self, address: u64, size: u8, current: u128, new: u128) -> Option<bool> {
        self.ram.compare_exchange(address, size, current, new)
    }

    fn read_register(&mut self, _: u16) -> Option<u64> {
        None
    }

    fn write_register(&mut self, _: u16, _: u64) -> bool {
        false
    }

    fn tlbi(&mut self, what: Tlbi, broadcast: bool) {
        if broadcast {
            self.tlbi.push(what);
        }
    }

    fn invalidate_code(&mut self, address: Option<u64>) {
        self.code.push(address);
    }
}

/// The translator as a `Machine`: a translator and a TLB of the interpreter's for each vCPU, over
/// one memory. What it is given at each `load` is the scenario's: the code cache and the TLBs are
/// emptied, as a guest that has just started has them.
struct Translating {
    ram: Arc<GuestRam>,
    translators: Vec<Translator>,
    mmus: Vec<Box<Mmu>>,
    plant: Option<Plant>,
}

impl Translating {
    fn new() -> Translating {
        let ram = Arc::new(GuestRam::new(0, simee_emu_a64diff::system::layout::RAM as u64).expect("guest RAM"));
        Translating { ram, translators: Vec::new(), mmus: Vec::new(), plant: None }
    }
}

impl SystemMachine for Translating {
    fn name(&self) -> String {
        match self.plant {
            Some(plant) => format!("translator with a fault planted: {plant:?}"),
            None => "translator".into(),
        }
    }

    fn load(&mut self, ram: &[u8], vcpus: usize) {
        self.ram.write(0, ram).expect("in RAM");
        while self.translators.len() < vcpus {
            let mut translator = Translator::new().expect("a translator");
            translator.map(0, Arc::new(RamRange::new(self.ram.clone(), 0, ram.len()).expect("all of it")));
            self.translators.push(translator);
        }
        self.mmus = (0..vcpus).map(|_| Box::new(Mmu::new())).collect();
        for translator in &mut self.translators {
            translator.code_changed(None);
            translator.flush_tlb();
        }
    }

    fn run(&mut self, vcpu: usize, cpu: &mut CpuState, pending: bool, budget: u64) -> Slice {
        let mut bus = Bus { ram: &self.ram, tlbi: Vec::new(), code: Vec::new() };
        let came = self.translators[vcpu].run(cpu, &mut self.mmus[vcpu], &mut bus, pending.then_some(Vector::Irq), budget);
        Slice { instructions: came.instructions, interrupted: came.interrupted, step: came.step, tlbi: bus.tlbi, code: bus.code }
    }

    fn tlbi(&mut self, vcpu: usize, what: Tlbi) {
        if self.plant != Some(Plant::BroadcastsIgnored) {
            self.mmus[vcpu].flush(what);
            self.translators[vcpu].flush_tlb();
        }
    }

    fn code_changed(&mut self, vcpu: usize, address: Option<u64>) {
        self.translators[vcpu].code_changed(address);
    }

    fn ram(&mut self) -> Vec<u8> {
        let mut bytes = vec![0; simee_emu_a64diff::system::layout::RAM];
        self.ram.read(0, &mut bytes).expect("in RAM");
        bytes
    }
}

/// Whole machines, a group at a time: page tables, exceptions, interrupts, cache maintenance and a
/// second vCPU, over the programs of the branching test (`system::scenario`).
fn machines(group: Group, default_rounds: u64) {
    let (seed, rounds) = run_of(&format!("translator, whole machines, {}", group.name()), default_rounds);
    let mut reference = simee_emu_a64diff::system::run::Interpreters::new();
    let mut translating = Translating::new();
    // `scripts/a64-plant.sh`: the second vCPU's broadcasts don't reach the first (the fault of the `cores` group).
    if group == Group::Cores && simee_emu_a64diff::setting("A64DIFF_PLANT", 0) != 0 {
        translating.plant = Some(Plant::BroadcastsIgnored);
    }
    let mut random = Random::of(seed, group.name());
    let mut failures = Vec::new();
    // `A64DIFF_ONLY=<round>` runs that one round of the seed, and `A64DIFF_SHRINK=0` leaves what differs as it is.
    let only = simee_emu_a64diff::setting("A64DIFF_ONLY", u64::MAX);
    let shrinking = simee_emu_a64diff::setting("A64DIFF_SHRINK", 1) != 0;
    for round in 0..rounds {
        let scenario = generate(&mut random, group);
        if only != u64::MAX && only != round {
            continue;
        }
        if let Some(found) = compare(&mut reference, &mut translating, &scenario) {
            let small = if shrinking { shrink(&mut reference, &mut translating, &scenario) } else { scenario.clone() };
            let again = compare(&mut reference, &mut translating, &small).unwrap_or_default();
            failures.push(format!("round {round}:\n{found}shrunk:\n{}{again}", small.describe()));
            if failures.len() >= 3 {
                break;
            }
        }
    }
    let Reached { exceptions, interrupts, .. } = &reference.reached;
    println!(
        "{}: {rounds} scenarios, exceptions by class {exceptions:?}, {interrupts} interrupts; {:?}",
        group.name(),
        translating.translators[0].stats()
    );
    assert!(
        failures.is_empty(),
        "A64DIFF_SEED={seed} A64DIFF_ROUNDS={rounds}: {} scenarios differ in group {}:\n{}",
        failures.len(),
        group.name(),
        failures.join("\n")
    );
    let stats = translating.translators[0].stats();
    assert!(stats.translated > stats.interpreted, "{stats:?}");
}

#[test]
fn machines_faults() {
    machines(Group::Faults, 200);
}

#[test]
fn machines_tables() {
    machines(Group::Tables, 200);
}

#[test]
fn machines_rewrites() {
    machines(Group::Rewrites, 200);
}

#[test]
fn machines_privilege() {
    machines(Group::Privilege, 200);
}

#[test]
fn machines_cores() {
    machines(Group::Cores, 200);
}
