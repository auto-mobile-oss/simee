//! Generated code against a real CPU: `emu-x86gen`'s blocks, run by `emu-x86run`, as an engine beside KVM. A
//! fault, an access that generated code leaves to the interpreter, and an instruction that crosses a page take
//! its answer; a case with an instruction the generator doesn't know isn't compared.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use emu_hvf::GuestRam;
use emu_x86cache::{Block, BlockId};
use emu_x86cpu::{CpuModel, CpuState, Exception, rflags, seg, vector};
use emu_x86dec::{Insn, Mode, Op, decode};
use emu_x86gen::{HostCpu, Key, Point, Unit, generate};
use emu_x86interp::{By, Env, Flush, step};
use emu_x86run::{Area, Blocks, CodeMemory, Left, Memory, Vector};
use emu_x86walk::tlb::entry;
use emu_x86walk::{Access, Operation, Outcome as Walk, Page, physical, walk};
use simee_emu_x86diff::campaign::{self, Plan};
use simee_emu_x86diff::case::Case;
use simee_emu_x86diff::engine::Engine;
use simee_emu_x86diff::forms::{Group, cpu_model, offered};
use simee_emu_x86diff::interpreter::Interpreter;
use simee_emu_x86diff::kvm::{Kvm, host_cpu, is_amd};
use simee_emu_x86diff::layout::{self, PAGE, Ram};
use simee_emu_x86diff::leeway;
use simee_emu_x86diff::outcome::{End, Outcome, Slot};

struct Physical(Arc<GuestRam>);

impl Ram for Physical {
    fn read(&self, at: u64, into: &mut [u8]) {
        self.0.read(at, into).expect("inside the image");
    }

    fn write(&mut self, at: u64, from: &[u8]) {
        self.0.write(at, from).expect("inside the image");
    }
}

impl emu_x86walk::Memory for Physical {
    fn read(&mut self, at: u64) -> Option<u64> {
        let mut b = [0; 8];
        self.0.read(at, &mut b).ok().map(|()| u64::from_le_bytes(b))
    }

    fn compare_exchange(&mut self, at: u64, old: u64, new: u64) -> bool {
        let same = self.word(at) == old;
        if same {
            self.set_word(at, new);
        }
        same
    }
}

/// What the interpreter reaches: the image, through its page tables.
struct Machine {
    memory: Physical,
    model: CpuModel,
    vector: Vector,
}

fn by(s: &CpuState) -> By {
    if s.cpl() == 3 { By::User } else { By::Supervisor }
}

impl Machine {
    fn page(&mut self, s: &CpuState, va: u64, access: Access) -> Result<Page, Exception> {
        match walk(&mut self.memory, &s.paging(&self.model), va, access) {
            Walk::Mapped(page) => Ok(page),
            Walk::NotCanonical => Err(Exception::protection(0)),
            Walk::Fault(code) => Err(Exception::page_fault(code, va)),
            Walk::NoMemory(_) | Walk::Again => unreachable!("one CPU, and tables inside its memory"),
        }
    }

    /// The physical address of every byte, all of them checked.
    fn bytes(&mut self, s: &CpuState, at: u64, len: usize, access: Access) -> Result<Vec<u64>, Exception> {
        (0..len as u64).map(|i| at.wrapping_add(i)).map(|va| Ok(physical(self.page(s, va, access)?, va))).collect()
    }

    fn get(&mut self, s: &CpuState, at: u64, access: Access, into: &mut [u8]) -> Result<(), Exception> {
        let from = self.bytes(s, at, into.len(), access)?;
        for (b, p) in into.iter_mut().zip(from) {
            Ram::read(&self.memory, p, std::slice::from_mut(b));
        }
        Ok(())
    }
}

impl Env for Machine {
    fn fetch(&mut self, s: &CpuState, at: u64, into: &mut [u8; 15]) -> Result<usize, Exception> {
        let len = ((PAGE - at % PAGE) as usize).min(15);
        self.get(s, at, Access { kind: Operation::Fetch, by: by(s) }, &mut into[..len])?;
        Ok(len)
    }

    fn read(&mut self, s: &CpuState, at: u64, by: By, into: &mut [u8]) -> Result<(), Exception> {
        self.get(s, at, Access { kind: Operation::Read, by }, into)
    }

    fn write(&mut self, s: &CpuState, at: u64, by: By, from: &[u8]) -> Result<(), Exception> {
        for (p, b) in self.bytes(s, at, from.len(), Access { kind: Operation::Write, by })?.into_iter().zip(from) {
            self.memory.write(p, &[*b]);
        }
        Ok(())
    }

    fn update(&mut self, s: &CpuState, at: u64, size: usize, _: bool, f: &mut dyn FnMut(u128) -> Option<u128>) -> Result<(), Exception> {
        let access = Access { kind: Operation::Write, by: by(s) };
        let mut bytes = [0; 16];
        self.get(s, at, access, &mut bytes[..size])?;
        match f(u128::from_le_bytes(bytes)) {
            Some(new) => self.write(s, at, access.by, &new.to_le_bytes()[..size]),
            None => Ok(()),
        }
    }

    // Nothing the generator knows reaches the rest.
    fn port_read(&mut self, _: u16, _: &mut [u8]) {
        unreachable!()
    }
    fn port_write(&mut self, _: u16, _: &[u8]) {
        unreachable!()
    }
    fn msr_read(&mut self, _: u32) -> Result<u64, Exception> {
        unreachable!()
    }
    fn msr_write(&mut self, _: u32, _: u64) -> Result<(), Exception> {
        unreachable!()
    }
    fn cr8(&mut self) -> u8 {
        unreachable!()
    }
    fn set_cr8(&mut self, _: u8) {
        unreachable!()
    }
    fn flush(&mut self, _: &CpuState, _: Flush) {
        unreachable!()
    }
    fn tsc(&mut self) -> u64 {
        unreachable!()
    }
    fn cpuid(&mut self, _: u32, _: u32) -> [u32; 4] {
        unreachable!()
    }
    fn vector(&mut self, s: &mut CpuState, insn: &Insn, memory: Option<&mut [u8]>) -> Result<(), Exception> {
        self.vector.run(s, insn, memory)
    }
}

/// The blocks of one case: where each starts, its key and its points.
#[derive(Default)]
struct Table(Mutex<Vec<(u32, Key, Vec<Point>)>>);

impl Blocks for Table {
    fn point(&self, host: u32) -> Option<(Key, Point)> {
        let blocks = self.0.lock().unwrap();
        let (start, key, points) = blocks.iter().rfind(|b| b.0 <= host)?;
        Some((*key, *points.iter().rfind(|p| p.host <= host - start)?))
    }

    fn block(&self, host: u32) -> Option<BlockId> {
        self.0.lock().unwrap().iter().rposition(|b| b.0 <= host).map(|i| BlockId(i as u32))
    }
}

/// Whether an x87 store has just been held back by an exception: it touched no memory (SDM 1, 8.5.1), where generated
/// code looked for its page first.
fn held_back(s: &CpuState, insn: &Insn) -> bool {
    matches!(insn.opcode().1[0], 0xd8..=0xdf) && s.fpu.0[2] & 0x80 != 0
}

/// Whether the generator takes an instruction.
fn knows(key: &Key, bytes: &[u8]) -> bool {
    generate(HostCpu::default(), &offered(), key, Some(1), bytes, &mut Unit::default()).is_ok()
}

/// Room for one case's blocks, which are translated for it alone.
const CODE: u32 = 1 << 20;

struct Generated {
    area: Area,
    code: CodeMemory,
    memory: Memory,
    machine: Machine,
    slot: Slot,
    table: Table,
    next: u32,
}

impl Generated {
    fn new() -> Generated {
        let ram = Arc::new(GuestRam::new(0, layout::ram_len(1)).expect("RAM"));
        let mut memory = Physical(ram.clone());
        layout::build(&mut memory, 1);
        Generated {
            area: Area::new(&offered()).expect("an area"),
            code: CodeMemory::new(CODE).expect("code memory"),
            memory: Memory::new(ram),
            machine: Machine { memory, model: cpu_model(40), vector: Vector::new(&offered()).expect("stub memory") },
            slot: Slot::new(0),
            table: Table::default(),
            next: 0,
        }
    }

    /// The instruction at RIP, its bytes and more, and the bytes of its page from there.
    fn fetch(&mut self, s: &CpuState) -> Result<(Insn, Vec<u8>, Vec<u8>), Exception> {
        let access = Access { kind: Operation::Fetch, by: by(s) };
        let mut page = vec![0; (PAGE - s.rip % PAGE) as usize];
        let from = physical(self.machine.page(s, s.rip, access)?, s.rip);
        Ram::read(&self.machine.memory, from, &mut page);
        let mut bytes = page[..page.len().min(15)].to_vec();
        loop {
            match decode(&offered(), Mode::Bits64, &bytes, s.rip) {
                Ok(insn) => return Ok((insn, bytes, page)),
                Err(emu_x86dec::Fault::NeedMore) => {
                    let mut b = [0];
                    self.machine.get(s, s.rip.wrapping_add(bytes.len() as u64), access, &mut b)?;
                    bytes.push(b[0]);
                }
                Err(emu_x86dec::Fault::TooLong) => return Err(Exception::protection(0)),
                Err(_) => return Err(Exception::undefined()),
            }
        }
    }

    fn execute(&mut self, case: &Case) -> End {
        *self.area.state() = case.state(self.slot.at);
        let vectored = |e: Exception| End::Vector { vector: e.vector, code: e.code, address: e.address };
        let mut found: HashMap<Key, Block> = HashMap::new();
        for _ in 0..10_000 {
            let s = self.area.registers().clone();
            let (insn, bytes, page) = match self.fetch(&s) {
                Ok(it) => it,
                Err(e) => return vectored(e),
            };
            if insn.op() == Op::Int3 {
                self.area.registers_mut().rip = insn.next_pc();
                return End::Vector { vector: vector::BP, code: None, address: None };
            }
            // The mode too is new after such a `popf`: it may have set AC.
            let key = Key { pc: s.rip, frame: s.rip & !(PAGE - 1), mode: s.code_mode() };
            let mut unit = Unit::default();
            if !found.contains_key(&key) && generate(HostCpu::default(), &offered(), &key, Some(1), &page, &mut unit).is_ok() {
                self.code.write(self.next, &unit.code);
                let mut blocks = self.table.0.lock().unwrap();
                found.insert(key, Block { id: BlockId(blocks.len() as u32), entry: self.next });
                blocks.push((self.next, key, unit.points));
                self.next += (unit.code.len() as u32).next_multiple_of(16);
            }
            let Some(&block) = found.get(&key) else {
                // One that crosses into the next page is the interpreter's, if the generator knows it elsewhere.
                let elsewhere = Key { pc: key.frame, ..key };
                if !knows(&elsewhere, &bytes[..insn.len()]) || insn.len() <= page.len() {
                    return End::Unsupported("not generated".into());
                }
                match self.step(&insn) {
                    Some(e) => return vectored(e),
                    None => continue,
                }
            };
            let mut left = self.area.run(&self.code, &self.memory, &self.table, block);
            while let Left::Miss { va, access } = left {
                let Ok(page) = self.machine.page(&s, va, access) else { break };
                let host = self.memory.page(physical(page, va) & !(PAGE - 1)).expect("RAM");
                self.area.insert(va, entry(va, 0, page), host, page.writable && page.dirty);
                left = self.area.resume(&self.code, &self.memory, &self.table).expect("where the miss was");
            }
            if matches!(left, Left::Miss { .. } | Left::Interpret | Left::Exception(_)) {
                let rip = self.area.registers().rip;
                let (insn, bytes, _) = match self.fetch(&self.area.registers().clone()) {
                    Ok(it) => it,
                    Err(e) => return vectored(e),
                };
                // The first instruction the generator doesn't know, behind ones it does.
                let known = knows(&Key { pc: rip, ..key }, &bytes[..insn.len()]);
                if left == Left::Interpret && !known {
                    continue;
                }
                if let Some(e) = self.step(&insn) {
                    assert!(!matches!(left, Left::Exception(own) if own != e), "{left:?}, not {e:?}");
                    return vectored(e);
                }
                assert!(left == Left::Interpret || held_back(self.area.state(), &insn), "{left:?} for {insn:?}, which doesn't fault");
            }
        }
        End::Hang
    }

    /// Has the interpreter run the instruction. Its fault, if it raises one, with the state as it left it: a repeated
    /// string instruction's has moved on.
    fn step(&mut self, insn: &Insn) -> Option<Exception> {
        let mut s = self.area.state().clone();
        let done = step(&mut s, &mut self.machine, insn);
        *self.area.state() = s;
        done.err()
    }

    fn one(&mut self, case: &Case) -> Outcome {
        // No single-stepping, and 32-bit code is the interpreter's.
        if case.mode != Mode::Bits64 || case.rflags & rflags::TF != 0 {
            return Outcome::only(End::Unsupported("another mode".into()));
        }
        self.slot.fill(&mut self.machine.memory, case);
        self.area.flush(Flush::All);
        self.area.reset_returns();
        self.table.0.lock().unwrap().clear();
        self.next = 0;
        // The last case's code is written over through another mapping (SDM 3A 11.1.3).
        self.code.serialize();
        let end = self.execute(case);
        if matches!(end, End::Hang | End::Unsupported(_)) {
            return Outcome::only(end);
        }
        let s = self.area.state().clone();
        Outcome {
            end,
            gpr: s.gpr,
            rip: s.rip,
            rflags: s.rflags & rflags::DEFINED,
            selectors: s.seg.map(|s| s.selector),
            fs_base: s.seg[seg::FS].base,
            gs_base: s.seg[seg::GS].base,
            fpu: s.fpu,
            writes: self.slot.writes(&self.machine.memory, case),
            ports: Vec::new(),
            system: None,
        }
    }
}

impl Engine for Generated {
    fn name(&self) -> String {
        "generated code".into()
    }

    fn run(&mut self, cases: &[Case]) -> Vec<Outcome> {
        cases.iter().map(|c| self.one(c)).collect()
    }
}

/// Compares `cases` of each form but the segment and system ones, and prints the report.
fn compare(cases: u64) {
    if let Err(e) = Kvm::new() {
        assert!(std::env::var_os("EMU_X86DIFF_NEEDS_KVM").is_none(), "{e}");
        eprintln!("skipped: {e}");
        return;
    }
    // One generated by hand, to see that the engine runs anything: add rax, [rcx]; push rax.
    let o = Generated::new().run_one(&"64 user code=48030150 rax=1 rcx=4000 mem=4000:0200000000000000".parse().unwrap());
    assert_eq!((o.end, o.gpr[0], o.gpr[4]), (End::Vector { vector: 3, code: None, address: None }, 3, 0x47f8));
    assert_eq!(o.writes, [(0x47f8, vec![3, 0, 0, 0, 0, 0, 0, 0])]);

    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let plan = Plan {
        modes: vec![Mode::Bits64],
        groups: vec![Group::Integer, Group::Mmx, Group::X87, Group::Sse],
        cases,
        threads,
        ..Plan::default()
    };
    let real = || Kvm::new().map(|k| Box::new(k) as Box<dyn Engine>).map_err(|e| e.to_string());
    let generated = || Ok(Box::new(Generated::new()) as Box<dyn Engine>);
    let skip = if is_amd() { leeway::on_amd } else { leeway::leeway };
    let report = campaign::run(&plan, &real, &generated, &skip).expect("both engines");
    let skipped: u64 = report.skipped.values().sum();
    println!("{}\n{report}\n{skipped} of {} cases not compared", host_cpu(), report.cases);
    assert!(report.failures.is_empty());
    assert!(report.cases - skipped > report.cases / 4, "most cases weren't compared");
}

/// F3 90 with REX.B: `pause` to Intel's CPUs, `xchg r8, rax` to AMD's. The guest's CPU is an Intel, so the decoder and
/// generated code say `pause` on both.
#[test]
fn f3_90_with_rex_b_is_a_pause_as_on_intel() {
    let Ok(mut kvm) = Kvm::new() else { return assert!(std::env::var_os("EMU_X86DIFF_NEEDS_KVM").is_none(), "no KVM") };
    for code in ["f34190", "f34990"] {
        let case: Case = format!("64 user code={code} rax=1 r8=2").parse().unwrap();
        let real = kvm.run_one(&case);
        println!("{}: {code} leaves rax {} and r8 {}", host_cpu(), real.gpr[0], real.gpr[8]);
        assert_eq!((real.gpr[0], real.gpr[8]), if is_amd() { (2, 1) } else { (1, 2) }, "{code}");
        let ours = Generated::new().run_one(&case);
        assert_eq!((ours.end, ours.gpr[0], ours.gpr[8]), (real.end, 1, 2), "{code}");
    }
}

/// An x87 exception that waits is raised by the MMX instructions, one that uses XMM registers as well among them. Whether by
/// a conversion from memory, which touches no MM register, is what the manual says of `cvtpi2pd` alone (SDM 2A); and what
/// comes first of it, an operand that isn't aligned and a page that is missing.
#[test]
fn an_x87_exception_that_waits_is_raised_where_the_cpu_raises_it() {
    let Ok(mut kvm) = Kvm::new() else { return assert!(std::env::var_os("EMU_X86DIFF_NEEDS_KVM").is_none(), "no KVM") };
    println!("{}", host_cpu());
    let (mut generated, mut interpreter) = (Generated::new(), Interpreter::new(40));
    let codes = [
        ("cvtpi2ps xmm0, [rbx]", "0f2a03"),
        ("cvtpi2pd xmm0, [rbx]", "660f2a03"),
        ("cvtpi2ps xmm0, mm1", "0f2ac1"),
        ("cvtpi2pd xmm0, mm1", "660f2ac1"),
        ("cvtps2pi mm0, [rbx]", "0f2d03"),
        ("movq mm0, [rbx]", "0f6f03"),
        ("movq2dq xmm0, mm1", "f30fd6c1"),
        ("movdq2q mm0, xmm1", "f20fd6c1"),
        ("movaps xmm0, [rbx]", "0f2803"),
        ("fld dword ptr [rbx]", "d903"),
    ];
    let mut wrong = Vec::new();
    for (name, code) in codes {
        // Data, not aligned, and where nothing is.
        for at in ["4000", "4004", "40000000", "40000004"] {
            for waits in ["", " fcw=7b03 fsw=8480"] {
                let case: Case =
                    format!("64 user code={code} rbx={at} mem=4000:0100000002000000030000000400000005000000{waits}").parse().unwrap();
                let real = kvm.run_one(&case);
                let own = [generated.run_one(&case), interpreter.run_one(&case)];
                println!("{name} at {at}{waits}: {:?}", real.end);
                for (engine, own) in ["generated code", "the interpreter"].iter().zip(own) {
                    let tag = |o: &Outcome| (o.end.clone(), o.fpu.0[..5].to_vec(), o.fpu.0[160..176].to_vec());
                    if tag(&own) != tag(&real) {
                        wrong.push(format!("{name} at {at}{waits}: {:x?} by {engine}, not {:x?}", tag(&own), tag(&real)));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn generated_code_agrees_with_the_cpu() {
    compare(std::env::var("EMU_X86DIFF_CASES").ok().and_then(|n| n.parse().ok()).unwrap_or(100));
}

#[test]
#[ignore = "a longer comparison, whose report says how fast it goes"]
fn speed_of_a_long_comparison() {
    f3_90_with_rex_b_is_a_pause_as_on_intel();
    compare(2_000);
}
