//! Blocks of the generator, run on the CPU they are for, against the interpreter: the same programs, made
//! at random from everything the generator takes, on a memory of their own each. What must agree is every
//! register, RIP, the flags the manuals define, memory, and the fault with the state it finds.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use emu_hvf::GuestRam;
use emu_x86cache::{Block, BlockId, PageId, Patch};
use emu_x86cpu::{CpuState, Exception, Segment, cr0, cr4, efer, rflags, seg};
use emu_x86dec::{Insn, Mode, Model, decode};
use emu_x86gen::{ExitKind, HostCpu, Key, Point, Unit, generate};
use emu_x86interp::{By, Env, Flush, step, undefined_flags_in, undefined_result};
use emu_x86walk::tlb::{Entry, entry};
use emu_x86walk::{Operation, Page, Size};
use simee_emu_x86run::{Area, Blocks, CodeMemory, Left, Memory};

/// A program's page, and the number it has in this process.
const CODE: u64 = 0x40_1000;
const NUMBER: u32 = 7;
/// Data: pages 0 and 1 may be written, 2 is missing, 3 is read-only, 4 is the kernel's or the user's, whichever the
/// program isn't.
const DATA: u64 = 0x7f12_3456_0000;
const PAGES: u64 = 5;

/// splitmix64.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let z = (self.0 ^ self.0 >> 30).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        let z = (z ^ z >> 27).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ z >> 31
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn one_in(&mut self, n: u64) -> bool {
        self.below(n) == 0
    }
}

/// Who may use a data page, by its number. `None` where there is none.
fn page(va: u64, user: bool) -> Option<Page> {
    let n = (va.wrapping_sub(DATA)) >> 12;
    (n < PAGES && n != 2).then(|| Page {
        frame: (n + 16) << 12,
        size: Size::Small,
        writable: n != 3,
        user: user != (n == 4),
        no_execute: true,
        global: false,
        dirty: n != 3,
    })
}

/// The interpreter's way to a memory.
struct World {
    ram: Arc<GuestRam>,
    user: bool,
}

impl World {
    /// The physical address of each byte.
    fn find(&self, s: &CpuState, at: u64, by: By, write: bool, len: usize) -> Result<Vec<u64>, Exception> {
        let user = by == By::User;
        (0..len as u64)
            .map(|i| {
                let va = at.wrapping_add(i);
                let allowed = |p: &Page| (!write || p.writable) && (if user { p.user } else { !p.user || s.rflags & rflags::AC != 0 });
                let code = u32::from(write) << 1 | u32::from(user) << 2;
                match page(va, self.user) {
                    Some(p) if allowed(&p) => Ok(p.frame | va & 4095),
                    p => Err(Exception::page_fault(code | u32::from(p.is_some()), va)),
                }
            })
            .collect()
    }
}

impl Env for World {
    fn fetch(&mut self, _: &CpuState, _: u64, _: &mut [u8; 15]) -> Result<usize, Exception> {
        unreachable!("decoded already")
    }
    fn read(&mut self, s: &CpuState, at: u64, by: By, into: &mut [u8]) -> Result<(), Exception> {
        let from = self.find(s, at, by, false, into.len())?;
        for (b, p) in into.iter_mut().zip(from) {
            self.ram.read(p, std::slice::from_mut(b)).expect("in RAM");
        }
        Ok(())
    }
    fn write(&mut self, s: &CpuState, at: u64, by: By, from: &[u8]) -> Result<(), Exception> {
        for (b, p) in from.iter().zip(self.find(s, at, by, true, from.len())?) {
            self.ram.write(p, &[*b]).expect("in RAM");
        }
        Ok(())
    }
    fn update(&mut self, s: &CpuState, at: u64, size: usize, _: bool, f: &mut dyn FnMut(u128) -> Option<u128>) -> Result<(), Exception> {
        let by = if s.cpl() == 3 { By::User } else { By::Supervisor };
        self.find(s, at, by, true, size)?;
        let mut bytes = [0; 16];
        self.read(s, at, by, &mut bytes[..size])?;
        match f(u128::from_le_bytes(bytes)) {
            Some(new) => self.write(s, at, by, &new.to_le_bytes()[..size]),
            None => Ok(()),
        }
    }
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
    fn vector(&mut self, _: &mut CpuState, _: &Insn, _: Option<&mut [u8]>) -> Result<(), Exception> {
        unreachable!()
    }
}

/// A program: its instructions with their addresses, and where it ends.
#[derive(Clone, Debug)]
struct Program {
    bytes: Vec<u8>,
    insns: HashMap<u64, Insn>,
    order: Vec<u64>,
}

impl Program {
    fn new(parts: &[Vec<u8>], at: u64) -> Program {
        let bytes = parts.concat();
        let (mut insns, mut order, mut pc) = (HashMap::new(), Vec::new(), at);
        for p in parts {
            insns.insert(pc, decode(&Model::ANDROID, Mode::Bits64, p, pc).expect("an instruction"));
            order.push(pc);
            pc += p.len() as u64;
        }
        Program { bytes, insns, order }
    }
}

/// How a program ended: it left its instructions, or one faulted.
#[derive(Clone, Debug, PartialEq)]
struct End {
    state: CpuState,
    fault: Option<Exception>,
}

/// The interpreter's answer, with the flags nobody defines at the end. `Err` with how many of the program's
/// instructions to keep when one would do something undefined, or it runs for ever.
fn interpret(world: &mut World, program: &Program, mut s: CpuState) -> Result<(End, u64), usize> {
    let mut undefined = 0;
    for _ in 0..2000 {
        let Some(insn) = program.insns.get(&s.rip) else { return Ok((End { state: s, fault: None }, undefined)) };
        let here = program.order.iter().position(|a| *a == s.rip).expect("in order");
        let f = insn.flags();
        if f.read & undefined != 0 || unclear(world, &s, insn) {
            return Err(here);
        }
        let may = undefined_flags_in(&s, insn);
        let before = s.clone();
        if let Err(e) = step(&mut s, world, insn) {
            return Ok((End { state: before, fault: Some(e) }, undefined));
        }
        // A shift by nothing defines nothing.
        let wrote = if may == 0 && s.rflags == before.rflags { 0 } else { f.written | f.cleared | f.set };
        undefined = undefined & !wrote | may;
    }
    Err(program.order.len() / 2)
}

/// Whether the result itself is undefined.
fn unclear(world: &mut World, s: &CpuState, insn: &Insn) -> bool {
    use emu_x86dec::{Op, Operand};
    let source = match insn.operand(1) {
        Some(Operand::Reg(r)) if r.is_gpr() => s.gpr[r.number()],
        Some(Operand::Mem(m)) if matches!(insn.op(), Op::Bsf | Op::Bsr) => {
            let base = [seg::FS, seg::GS].into_iter().find(|n| m.seg.number() == *n).map_or(0, |n| s.seg[n].base);
            let mut bytes = [0; 8];
            let at = base.wrapping_add(m.offset(|r| s.gpr[r.number()]));
            let by = if s.cpl() == 3 { By::User } else { By::Supervisor };
            if world.read(s, at, by, &mut bytes[..usize::from(m.size)]).is_err() {
                return false;
            }
            u64::from_le_bytes(bytes)
        }
        _ => 1,
    };
    let mask = match insn.operand(1) {
        Some(Operand::Reg(r)) if r.size() < 8 => (1 << (8 * r.size())) - 1,
        _ => u64::MAX,
    };
    undefined_result(s, insn, source & mask)
}

struct Entered {
    start: u32,
    key: Key,
    unit: Unit,
}

/// The blocks, the last one last.
#[derive(Default)]
struct Table(Mutex<Vec<Entered>>);

impl Blocks for Table {
    fn point(&self, host: u32) -> Option<(Key, Point)> {
        let blocks = self.0.lock().expect("the blocks");
        let b = blocks.iter().rfind(|b| b.start <= host)?;
        Some((b.key, *b.unit.points.iter().rfind(|p| p.host <= host - b.start)?))
    }

    fn block(&self, host: u32) -> Option<BlockId> {
        let blocks = self.0.lock().expect("the blocks");
        blocks.iter().rposition(|b| b.start <= host).map(|i| BlockId(i as u32))
    }
}

/// How often each thing happened, so that a test can say that it did.
#[derive(Clone, Copy, Debug, Default)]
struct Seen {
    programs: u64,
    faults: u64,
    misses: u64,
    interpreted: u64,
    linked: u64,
    exceptions: u64,
    blocks: u64,
}

/// The CPU with generated code.
struct Cpu {
    area: Area,
    code: CodeMemory,
    memory: Memory,
    world: World,
    table: Table,
    next: u32,
    seen: Seen,
}

const CACHE: u32 = 64 << 20;

fn ram() -> Arc<GuestRam> {
    Arc::new(GuestRam::new(0, 1 << 20).expect("RAM"))
}

impl Cpu {
    fn new() -> Cpu {
        let ram = ram();
        Cpu {
            area: Area::new().expect("an area"),
            code: CodeMemory::new(CACHE).expect("code memory"),
            memory: Memory::new(ram.clone()),
            world: World { ram, user: true },
            table: Table::default(),
            next: 0,
            seen: Seen::default(),
        }
    }

    fn translate(&mut self, key: Key, source: &[u8]) -> Option<Block> {
        let mut unit = Unit::default();
        generate(HostCpu::default(), &Model::ANDROID, &key, Some(NUMBER), source, &mut unit).ok()?;
        let start = self.next;
        self.next += (unit.code.len() as u32).next_multiple_of(16);
        self.code.write(start, &unit.code);
        let mut blocks = self.table.0.lock().expect("the blocks");
        blocks.push(Entered { start, key, unit });
        self.seen.blocks += 1;
        Some(Block { id: BlockId(blocks.len() as u32 - 1), entry: start })
    }

    /// Points an exit at a block, as the cache would.
    fn link(&mut self, (from, exit): (BlockId, u16), to: Block) {
        let blocks = self.table.0.lock().expect("the blocks");
        let (a, b) = (&blocks[from.0 as usize], &blocks[to.id.0 as usize]);
        let e = a.unit.exits[usize::from(exit)];
        assert_eq!(e.target, b.key.pc);
        let to = if e.kind == ExitKind::OtherPage { b.start + b.unit.outer.expect("an outer entry") } else { b.start };
        self.code.patch(Patch { at: a.start + e.at, to });
        self.seen.linked += 1;
    }

    /// Runs the program from `state` to its end.
    fn run(&mut self, program: &Program, state: &CpuState, random: &mut Random) -> End {
        let mode = state.code_mode();
        self.world.user = mode.cpl() == 3;
        if self.next > CACHE - (1 << 20) {
            (self.code, self.table, self.next) = (CodeMemory::new(CACHE).expect("code memory"), Table::default(), 0);
        }
        self.area.flush(Flush::All);
        self.area.reset_returns();
        *self.area.state() = state.clone();
        let mut found: HashMap<u64, Block> = HashMap::new();
        let mut from = None;
        self.seen.programs += 1;
        loop {
            let rip = self.area.registers().rip;
            if !program.insns.contains_key(&rip) {
                return End { state: self.area.state().clone(), fault: None };
            }
            let key = Key { pc: rip, frame: CODE, mode };
            let block = match found.get(&rip) {
                Some(b) => *b,
                None => {
                    let block = self.translate(key, &program.bytes[(rip - program.order[0]) as usize..]).expect("the generator takes it");
                    found.insert(rip, block);
                    block
                }
            };
            if let Some(exit) = from.take().filter(|_| !random.one_in(3)) {
                self.link(exit, block);
            }
            if random.one_in(2) {
                let code = Page {
                    frame: CODE,
                    size: Size::Small,
                    writable: false,
                    user: mode.cpl() == 3,
                    no_execute: false,
                    global: false,
                    dirty: false,
                };
                self.area.set_page(&key, entry(rip, 0, code), PageId(NUMBER));
                self.area.set_jump(&key, block);
            }
            if random.one_in(4) {
                self.area.flush(Flush::All);
            }
            let mut left = self.area.run(&self.code, &self.memory, &self.table, block);
            while let Left::Miss { va, access } = left {
                self.seen.misses += 1;
                let by_user = access.by == By::User;
                let both = state.rflags & rflags::AC != 0;
                let ok = |p: &Page| (access.kind != Operation::Write || p.writable) && (p.user == by_user || both);
                let Some(p) = page(va, self.world.user).filter(ok) else { break };
                let e: Entry = entry(va, 0, p);
                let host = self.memory.page(p.frame).expect("RAM");
                self.area.insert(va, e, host, p.writable);
                left = self.area.resume(&self.code, &self.memory, &self.table).expect("where the miss was");
            }
            match left {
                Left::NoBlock { from: exit } => from = exit,
                Left::Request => {}
                // What a machine does with these: the interpreter runs the instruction, and faults if it does.
                Left::Miss { .. } | Left::Interpret | Left::Exception(_) => {
                    let mut s = self.area.state().clone();
                    let insn =
                        program.insns.get(&s.rip).unwrap_or_else(|| panic!("{left:?} at {:#x}, where nothing is\n{program:x?}", s.rip));
                    let before = s.clone();
                    self.seen.interpreted += 1;
                    match step(&mut s, &mut self.world, insn) {
                        Err(e) => {
                            self.seen.faults += 1;
                            if let Left::Exception(own) = left {
                                assert_eq!(own, e, "{insn:?}");
                                self.seen.exceptions += 1;
                            }
                            return End { state: before, fault: Some(e) };
                        }
                        Ok(_) => assert!(left == Left::Interpret, "{left:?} for {insn:?}, which doesn't fault"),
                    }
                    *self.area.state() = s;
                }
            }
        }
    }
}

/// An instruction the generator takes.
fn instruction(r: &mut Random) -> Vec<u8> {
    loop {
        let mut b = Vec::new();
        match r.below(20) {
            0 | 1 => b.push(0x66),
            2 => b.push(0xf0),
            3 => b.push(0xf3),
            4 => b.push([0x64, 0x65][r.below(2) as usize]),
            5 => b.push(0x67),
            6 => b.push(0xf2),
            _ => {}
        }
        if !r.one_in(3) {
            b.push(0x40 | r.below(16) as u8 | if r.one_in(2) { 8 } else { 0 });
        }
        match r.below(5) {
            0 | 1 => b.push(0x0f),
            2 if r.one_in(10) => b.extend([0x0f, 0x38]),
            _ => {}
        }
        b.push(r.next() as u8);
        // ModRM: a register, or memory not far from one.
        let modrm = r.next() as u8;
        b.push(if modrm >> 6 == 2 && !r.one_in(8) { modrm & 0x7f } else { modrm });
        if modrm < 0xc0 && modrm & 7 == 4 {
            // Mostly no index.
            b.push(if r.one_in(3) { r.next() as u8 } else { 0x20 | r.below(8) as u8 });
        }
        let small = [0, 0, 1, 7, 8, 0x10, 0x40, 0x7f, 0x80, 0xf8, 0xff, r.next() as u8];
        b.push(small[r.below(small.len() as u64) as usize]);
        b.extend(if r.one_in(3) { [0, 0, 0, 0, 0, 0, 0] } else { r.next().to_le_bytes()[..7].try_into().expect("7 bytes") });
        b.truncate(15);
        let Ok(insn) = decode(&Model::ANDROID, Mode::Bits64, &b, CODE) else { continue };
        b.truncate(insn.len());
        // What it reads there would be the program's own code, which isn't data here.
        if insn.mem().is_some_and(|m| m.rip_relative) {
            continue;
        }
        let key = Key { pc: CODE, frame: CODE, mode: emu_x86cpu::CodeMode(2) };
        if generate(HostCpu::default(), &Model::ANDROID, &key, None, &b, &mut Unit::default()).is_ok() {
            return b;
        }
    }
}

/// 64-bit code in ring 3 or 0, with registers that often point at data.
fn state(r: &mut Random) -> CpuState {
    let mut s = CpuState::reset(true);
    let user = r.one_in(2);
    let dpl = if user { 3 << 5 } else { 0 };
    let data = Segment { selector: 0, attrs: 0xc093 | dpl, limit: u32::MAX, base: 0 };
    s.seg = [data; 6];
    s.seg[seg::CS] = Segment { attrs: 0xa09b | dpl, ..data };
    s.msr.efer = efer::LMA | efer::LME;
    s.cr0 = cr0::PE | cr0::PG | cr0::WP;
    s.cr4 = cr4::SMAP | cr4::OSFXSR;
    s.rflags = rflags::ONE | rflags::IF | r.next() & rflags::ARITHMETIC | if !user && r.one_in(2) { rflags::AC } else { 0 };
    for reg in &mut s.gpr {
        *reg = match r.below(8) {
            0..=3 => DATA + r.below(PAGES * 4096),
            4 => r.below(80),
            5 => r.next(),
            6 => [0, 1, u64::MAX, 1 << 63, i64::MAX as u64, 0x7fff_ffff, 0x8000_0000, 0xffff_ffff][r.below(8) as usize],
            _ => DATA + 4096 - r.below(20),
        };
    }
    if !r.one_in(4) {
        s.gpr[4] = DATA + 4096 + 8 * r.below(400);
    }
    for n in [seg::FS, seg::GS] {
        s.seg[n].base = [DATA, DATA + 0x800, 0, DATA.wrapping_neg()][r.below(4) as usize];
    }
    s.rip = CODE;
    s
}

fn data(ram: &GuestRam) -> Vec<u8> {
    let mut all = vec![0; (PAGES as usize) << 12];
    ram.read(16 << 12, &mut all).expect("in RAM");
    all
}

/// Runs one program both ways and compares.
fn compare(cpu: &mut Cpu, other: &mut World, parts: &[Vec<u8>], start: &CpuState, fill: u64, random: &mut Random) {
    let mut memory = Vec::new();
    let mut r = Random(fill);
    // Data that is often an address or small, like the registers.
    while memory.len() < (PAGES as usize) << 12 {
        let v = match r.below(4) {
            0 => DATA + r.below(PAGES * 4096),
            1 => r.below(256),
            2 => CODE,
            _ => r.next(),
        };
        memory.extend(v.to_le_bytes());
    }
    other.user = start.cpl() == 3;
    let mut parts = parts;
    let (program, expect, undefined) = loop {
        other.ram.write(16 << 12, &memory).expect("in RAM");
        let program = Program::new(parts, start.rip);
        match interpret(other, &program, start.clone()) {
            Ok((end, undefined)) => break (program, end, undefined),
            Err(0) => return,
            Err(n) => parts = &parts[..n],
        }
    };
    cpu.world.ram.write(16 << 12, &memory).expect("in RAM");
    let got = cpu.run(&program, start, random);
    let known = |s: &CpuState| CpuState { rflags: s.rflags & !undefined, ..s.clone() };
    let show = || {
        let list: Vec<String> = parts.iter().map(|p| format!("{p:02x?}")).collect();
        format!("fill {fill:#x}\nfrom {:x?} flags {:#x}\n{}", start.gpr, start.rflags, list.join("\n"))
    };
    assert_eq!(got.fault, expect.fault, "{}", show());
    assert_eq!(
        (got.state.rip, got.state.rflags & !undefined),
        (expect.state.rip, expect.state.rflags & !undefined),
        "RIP and flags\n{}",
        show()
    );
    for (n, (a, b)) in got.state.gpr.iter().zip(expect.state.gpr).enumerate() {
        assert_eq!(*a, b, "register {n}: {a:#x}, not {b:#x}\n{}", show());
    }
    assert_eq!(known(&got.state), known(&expect.state), "{}", show());
    let (a, b) = (data(&cpu.world.ram), data(&other.ram));
    let wrong: BTreeSet<usize> = (0..a.len()).filter(|&i| a[i] != b[i]).collect();
    assert!(wrong.is_empty(), "memory at {wrong:x?}\n{}", show());
}

fn programs(seed: u64, count: u64, len: u64) -> Seen {
    let (mut cpu, mut other) = (Cpu::new(), World { ram: ram(), user: true });
    for n in 0..count {
        let mut r = Random(seed ^ n.wrapping_mul(0x2545_f491_4f6c_dd1d));
        let parts: Vec<Vec<u8>> = (0..1 + r.below(len)).map(|_| instruction(&mut r)).collect();
        let start = state(&mut r);
        let fill = r.next();
        compare(&mut cpu, &mut other, &parts, &start, fill, &mut r);
    }
    println!("{:?}", cpu.seen);
    cpu.seen
}

#[test]
fn single_instructions_do_what_the_interpreter_does() {
    let seen = programs(1, 60_000, 1);
    assert!(seen.faults > 1000 && seen.misses > 5000 && seen.exceptions > 100, "{seen:?}");
}

#[test]
fn programs_do_what_the_interpreter_does() {
    let seen = programs(2, 30_000, 12);
    assert!(seen.faults > 1000 && seen.linked > 1000, "{seen:?}");
}
