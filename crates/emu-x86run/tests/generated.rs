//! Blocks of the generator, run on the CPU they are for, against the interpreter: the same programs, made
//! at random from everything the generator takes, on a memory of their own each. What must agree is every
//! register, RIP, the flags the manuals define, memory, and the fault with the state it finds.
//!
//! [`moved`] runs the same tests once more on blocks made for another address and moved to where the program is.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

#[path = "generated/compat.rs"]
mod compat;
#[path = "generated/moved.rs"]
mod moved;

use std::collections::{BTreeSet, HashMap};
use std::ops::Range;
use std::sync::{Arc, Mutex, OnceLock};

use emu_hvf::GuestRam;
use emu_x86cache::{Block, BlockId, NewCode, PageId, Patch};
use emu_x86cpu::{CodeMode, CodeSize, CpuState, Exception, Segment, cr0, cr4, efer, rflags, seg};
use emu_x86dec::{Feature, Insn, Mode, Model, Op, decode};
use emu_x86gen::{Counts, ExitKind, HostCpu, Key, Point, Unit, generate, generate_counting};
use emu_x86interp::{By, Env, Flush, Step, undefined_flags_in, undefined_result};
use emu_x86walk::tlb::{Entry, entry};
use emu_x86walk::{Operation, Page, Size};
use simee_emu_x86run::{Area, Blocks, CodeMemory, Left, Memory, Vector, sha_aes};

/// Where a program and its data are.
#[derive(Clone, Copy, Debug)]
struct Place {
    /// Programs start here, or near the end of this page.
    code: u64,
    /// Pages 0 and 1 may be written, 2 is missing, 3 is read-only, 4 is the kernel's or the user's, whichever the
    /// program isn't.
    data: u64,
}

const PAGES: u64 = 5;
/// The number of the program's first page in this process. The next has the next one.
const NUMBER: u32 = 7;

/// A `fill` below this gives memory whose bytes are all its last one, but for a few, so that comparisons go on for long.
const ALIKE: u64 = 1 << 20;

const CODE: u64 = 0x40_1000;
const LOW: Place = Place { code: CODE, data: 0x7f12_3456_0000 };
/// Far from the data and near it, which an operand relative to RIP needs; and where addresses are more than 31 bits,
/// more than 31 but negative ones that fit, and more than 32 either way.
const PLACES: [Place; 5] = [
    LOW,
    Place { code: CODE, data: 0x50_0000 },
    Place { code: 0x7f12_3450_1000, data: 0x7f12_3456_0000 },
    Place { code: 0xffff_ffff_8100_1000, data: 0xffff_ffff_8180_0000 },
    Place { code: 0xffff_c900_0010_1000, data: 0xffff_c900_4000_0000 },
];

impl Place {
    /// Which of the program's pages.
    fn page(&self, pc: u64) -> u32 {
        ((pc - self.code) >> 12) as u32
    }
}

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

/// The interpreter's way to a memory.
struct World {
    ram: Arc<GuestRam>,
    place: Place,
    user: bool,
    vector: Vector,
}

impl World {
    fn new() -> World {
        World { ram: ram(), place: LOW, user: true, vector: Vector::new(&offered()).expect("stub memory") }
    }

    /// Who may use a data page, by its number. `None` where there is none.
    fn page(&self, va: u64) -> Option<Page> {
        let n = va.wrapping_sub(self.place.data) >> 12;
        (n < PAGES && n != 2).then(|| Page {
            frame: (n + 16) << 12,
            size: Size::Small,
            writable: n != 3,
            user: self.user != (n == 4),
            no_execute: true,
            global: false,
            dirty: n != 3,
        })
    }

    /// The physical address of each byte.
    fn find(&self, s: &CpuState, at: u64, by: By, write: bool, len: usize) -> Result<Vec<u64>, Exception> {
        let user = by == By::User;
        (0..len as u64)
            .map(|i| {
                let va = at.wrapping_add(i);
                let allowed = |p: &Page| (!write || p.writable) && (if user { p.user } else { !p.user || s.rflags & rflags::AC != 0 });
                let code = u32::from(write) << 1 | u32::from(user) << 2;
                match self.page(va) {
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
    fn update(
        &mut self,
        s: &CpuState,
        at: u64,
        by: By,
        size: usize,
        _: bool,
        f: &mut dyn FnMut(u128) -> Option<u128>,
    ) -> Result<(), Exception> {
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
    fn set_tsc_offset(&mut self, _: u64) {
        unreachable!()
    }
    fn random(&mut self, _: emu_x86interp::Random) -> Option<u64> {
        unreachable!()
    }
    fn cpuid(&mut self, _: u32, _: u32) -> [u32; 4] {
        unreachable!()
    }
    fn vector(&mut self, s: &mut CpuState, insn: &Insn, memory: Option<&mut [u8]>) -> Result<(), Exception> {
        self.vector.run(s, insn, memory)
    }
}

fn step(s: &mut CpuState, world: &mut World, insn: &Insn) -> Result<Step, Exception> {
    emu_x86interp::step(s, world, insn)
}

/// A program: its instructions with their addresses, and where it ends.
#[derive(Clone, Debug)]
struct Program {
    bytes: Vec<u8>,
    insns: HashMap<u64, Insn>,
    order: Vec<u64>,
}

/// The mode of the code a program is made of.
fn mode_of(mode: CodeMode) -> Mode {
    if mode.size() == CodeSize::Bits32 { Mode::Bits32 } else { Mode::Bits64 }
}

impl Program {
    fn new(parts: &[Vec<u8>], at: u64, mode: Mode) -> Program {
        let bytes = parts.concat();
        let (mut insns, mut order, mut pc) = (HashMap::new(), Vec::new(), at);
        while pc < at + bytes.len() as u64 {
            let insn = decode(&offered(), mode, &bytes[(pc - at) as usize..], pc).expect("an instruction");
            order.push(pc);
            pc += insn.len() as u64;
            insns.insert(order[order.len() - 1], insn);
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
            return Ok((End { state: failed(insn, s, before), fault: Some(e) }, undefined));
        }
        // A repeated string instruction that isn't done has written none yet.
        if s.rip == before.rip {
            continue;
        }
        // A shift by nothing defines nothing.
        let wrote = if may == 0 && s.rflags == before.rflags { 0 } else { f.written | f.cleared | f.set };
        undefined = undefined & !wrote | may;
    }
    Err(program.order.len() - 1)
}

/// The state after an instruction that faulted: as before it, but #XM leaves MXCSR's flags of it, and a repeated string instruction the
/// registers of its last whole iteration.
fn failed(insn: &Insn, after: CpuState, before: CpuState) -> CpuState {
    let repeated = (insn.rep() || insn.repne()) && matches!(insn.opcode().1[0], 0xa4..=0xa7 | 0xaa..=0xaf);
    if repeated { after } else { CpuState { fpu: after.fpu, ..before } }
}

/// Whether the result itself is undefined.
fn unclear(world: &mut World, s: &CpuState, insn: &Insn) -> bool {
    use emu_x86dec::Operand;
    // Whether a 32-bit access that runs past offset FFFFFFFF of a flat segment faults is up to the CPU (SDM 3A 6.3).
    if s.code_size() == CodeSize::Bits32
        && insn.mem().is_some_and(|m| m.offset(|r| s.gpr[r.number()]) & 0xffff_ffff > 0x1_0000_0000 - u64::from(m.size.max(1)))
    {
        return true;
    }
    let source = match insn.operand(1) {
        Some(Operand::Reg(r)) if r.is_gpr() && r.size() > 1 => s.gpr[r.number()],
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

/// What a guest is offered on this CPU.
fn offered() -> Model {
    if sha_aes() { Model::ANDROID_SHA_AES } else { Model::ANDROID }
}

fn amd() -> bool {
    static AMD: OnceLock<bool> = OnceLock::new();
    *AMD.get_or_init(|| std::fs::read_to_string("/proc/cpuinfo").is_ok_and(|info| info.contains("AuthenticAMD")))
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
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Seen {
    programs: u64,
    faults: u64,
    misses: u64,
    interpreted: u64,
    linked: u64,
    exceptions: u64,
    requests: u64,
    blocks: u64,
    /// Blocks of as many instructions as one may have.
    full: u64,
    /// Returns to a call whose block is for another mode.
    another_mode: u64,
    /// `syscall` and `sysretq` that the interpreter ran without a fault.
    calls_interpreted: u64,
    /// Blocks run by way of the jump cache alone.
    known: u64,
    /// Repeated string instructions that faulted after generated code had done a part of them.
    parts: u64,
    /// Times generated code was entered, or its next instruction interpreted.
    turns: u64,
    /// Blocks that were moved to where they ran, those of them whose page has a number over 128, and those that had to be made there.
    moved: u64,
    moved_long: u64,
    refused: u64,
    /// Repeated string instructions that the interpreter ran to their end, or the rest of one. Not how often it came back before that.
    strings_interpreted: u64,
    /// Accesses that an earlier one of their block checks for, as often as they were translated.
    covered: u64,
    /// Groups whose check failed, and blocks without groups that were linked to them.
    alone: u64,
    alone_linked: u64,
}

/// The CPU with generated code.
struct Cpu {
    area: Area,
    code: CodeMemory,
    memory: Memory,
    world: World,
    table: Table,
    /// RCX at the start of the program.
    count: u64,
    next: u32,
    seen: Seen,
    /// Where the tests put programs.
    places: &'static [Place],
    /// The number of the program's first page.
    first: u32,
    host: HostCpu,
    /// Where blocks come from when they aren't made where they run.
    moving: Option<moved::Moving>,
}

const CACHE: u32 = 64 << 20;

fn ram() -> Arc<GuestRam> {
    Arc::new(GuestRam::new(0, 1 << 20).expect("RAM"))
}

impl Cpu {
    fn new() -> Cpu {
        let world = World::new();
        Cpu {
            area: Area::new(&offered()).expect("an area"),
            code: CodeMemory::new(CACHE).expect("code memory"),
            memory: Memory::new(world.ram.clone()),
            world,
            table: Table::default(),
            count: 0,
            next: 0,
            seen: Seen::default(),
            places: &PLACES,
            first: NUMBER,
            host: HostCpu::default(),
            moving: None,
        }
    }

    /// The number of the page `pc` is in.
    fn number(&self, pc: u64) -> u32 {
        self.first + self.world.place.page(pc)
    }

    fn translate(&mut self, key: Key, source: &[u8]) -> Option<Block> {
        let mut unit = Unit::default();
        let page = &source[..source.len().min(4096 - (key.pc & 4095) as usize)];
        let number = self.number(key.pc);
        let mut counts = Counts::default();
        match self.moving.as_mut().filter(|m| !m.plain) {
            Some(m) => m.make(self.host, &key, [number, self.world.place.page(key.pc)], page, &mut unit, &mut self.seen)?,
            None => generate_counting(self.host, &offered(), &key, Some(number), page, &mut unit, &mut counts).ok()?,
        }
        // Not where the same program runs with moved blocks too, whose way has to be the same.
        if self.moving.is_none() {
            self.seen.covered += counts.covered;
        }
        let mut left = &page[..usize::from(unit.source_len)];
        let mut count = 0;
        while let Ok(insn) = decode(&offered(), mode_of(key.mode), left, 0) {
            (left, count) = (&left[insn.len()..], count + 1);
        }
        self.seen.full += u64::from(count == 64);
        Some(self.put(key, unit))
    }

    fn put(&mut self, key: Key, unit: Unit) -> Block {
        let start = self.next;
        self.next += (unit.code.len() as u32).next_multiple_of(16);
        let mut blocks = self.table.0.lock().expect("the blocks");
        let (of, id) = (self.code.id(), BlockId(blocks.len() as u32));
        self.code.write_block(NewCode { of, id, at: start, code: &unit.code });
        blocks.push(Entered { start, key, unit });
        self.seen.blocks += 1;
        Block { of, id, entry: start }
    }

    /// Points an exit at a block, as the cache would.
    fn link(&mut self, (from, exit): (BlockId, u16), to: Block) {
        let blocks = self.table.0.lock().expect("the blocks");
        let (a, b) = (&blocks[from.0 as usize], &blocks[to.id.0 as usize]);
        let e = a.unit.exits[usize::from(exit)];
        assert_eq!(e.target, b.key.pc);
        assert_eq!(e.kind == ExitKind::Alone, b.key.mode.has(CodeMode::ALONE));
        self.seen.alone_linked += u64::from(e.kind == ExitKind::Alone);
        let to = if e.kind == ExitKind::OtherPage { b.start + b.unit.outer.expect("an outer entry") } else { b.start };
        self.code.patch(Patch { of: self.code.id(), at: a.start + e.at, to });
        self.seen.linked += 1;
    }

    /// Runs the program from `state` to its end.
    fn run(&mut self, program: &Program, state: &CpuState, random: &mut Random) -> End {
        let place = self.world.place;
        self.world.user = state.cpl() == 3;
        if self.next > CACHE - (1 << 20) {
            (self.code, self.table, self.next) = (CodeMemory::new(CACHE).expect("code memory"), Table::default(), 0);
            // It keeps to the code memory it ran from last.
            self.area = Area::new(&offered()).expect("an area");
        }
        self.area.flush(Flush::All);
        self.area.reset_returns();
        *self.area.state() = state.clone();
        let mut found: HashMap<(u64, u32), Block> = HashMap::new();
        let (mut from, mut alone) = (None, false);
        self.seen.programs += 1;
        self.count = state.gpr[1];
        loop {
            self.seen.turns += 1;
            let rip = self.area.registers().rip;
            if !program.insns.contains_key(&rip) {
                return End { state: self.area.state().clone(), fault: None };
            }
            // As a machine does: the instruction behind an `sti` that the interpreter ran is the interpreter's too.
            if self.area.registers().blocked.after_sti {
                from = None;
                if let Some(e) = self.interpret(program, None) {
                    return e;
                }
                continue;
            }
            // `stac` and `clac`, which the interpreter runs, change it.
            let own = self.area.registers().code_mode();
            // A group's check has failed here.
            let mode = if std::mem::take(&mut alone) { CodeMode(own.0 | CodeMode::ALONE) } else { own };
            let key = Key { pc: rip, frame: rip & !4095, mode };
            let block = match found.get(&(rip, mode.0)) {
                Some(b) => *b,
                None => {
                    let Some(block) = self.translate(key, &program.bytes[(rip - program.order[0]) as usize..]) else {
                        // What 32-bit code leaves to the interpreter is more, and `compat` counts it.
                        assert!(
                            mode.size() == CodeSize::Bits32 || refused(mode.cpl(), &program.insns[&rip]),
                            "the generator takes {:?}",
                            program.insns[&rip]
                        );
                        from = None;
                        if let Some(e) = self.interpret(program, None) {
                            return e;
                        }
                        continue;
                    };
                    found.insert((rip, mode.0), block);
                    block
                }
            };
            if let Some(exit) = from.take().filter(|_| !random.one_in(3)) {
                self.link(exit, block);
            }
            if random.one_in(2) {
                let code = Page {
                    frame: place.code,
                    size: Size::Small,
                    writable: false,
                    user: mode.cpl() == 3,
                    no_execute: false,
                    global: false,
                    dirty: false,
                };
                let other = self.moving.as_ref().map_or(99, |m| m.other_number(place.page(rip)));
                self.area.set_page(&key, entry(rip, 0, code), PageId(if random.one_in(8) { other } else { self.number(rip) }));
                // A jump finds the one with groups.
                if mode == own {
                    self.area.set_jump(&key, block);
                }
            }
            if random.one_in(4) {
                self.area.flush(Flush::All);
            }
            if random.one_in(8) {
                self.area.remote().request(1);
            }
            self.area.hold_interrupt(random.one_in(8));
            // As a machine does: the interpreter leaves it on in the middle of a repeated string instruction.
            if self.area.registers().rflags & rflags::RF != 0 {
                self.area.registers_mut().rflags &= !rflags::RF;
            }
            let calls = self.area.returns_left();
            let known = if random.one_in(2) { self.area.run_known(&self.code, &self.memory, &self.table) } else { None };
            self.seen.known += u64::from(known.is_some());
            let mut left = known.unwrap_or_else(|| self.area.run(&self.code, &self.memory, &self.table, block));
            while let Left::Miss { va, access } = left {
                self.seen.misses += 1;
                let by_user = access.by == By::User;
                // AC opens a user's page to the kernel, and nothing to a user.
                let both = !by_user && self.area.registers().rflags & rflags::AC != 0;
                let ok = |p: &Page| (access.kind != Operation::Write || p.writable) && (p.user == by_user || both);
                let Some(p) = self.world.page(va).filter(ok) else { break };
                let e: Entry = entry(va, 0, p);
                let host = self.memory.page(p.frame).expect("RAM");
                self.area.insert(va, e, host, p.writable);
                left = self.area.resume(&self.code, &self.memory, &self.table).expect("where the miss was");
            }
            match left {
                Left::NoBlock { from: exit } => {
                    // It came out behind a call of its own, which wasn't for this mode or address.
                    self.seen.another_mode += u64::from(exit.is_none() && calls > self.area.returns_left());
                    from = exit;
                }
                Left::Alone { from: exit } => {
                    self.seen.alone += 1;
                    (from, alone) = (exit, true);
                }
                Left::Request => {
                    self.area.take_requests();
                    self.seen.requests += 1;
                }
                // The program's last was an `sti`, and what comes behind it would be the interpreter's.
                Left::Interpret if !program.insns.contains_key(&self.area.registers().rip) => {}
                // What a machine does with these: the interpreter runs the instruction, and faults if it does.
                Left::Miss { .. } | Left::Interpret | Left::Exception(_) => {
                    // A machine looks before it goes in again. Nothing polls between string instructions, and each is the interpreter's
                    // for as long as there is a request.
                    if self.area.has_requests() {
                        self.area.take_requests();
                        self.seen.requests += 1;
                    }
                    if let Some(e) = self.interpret(program, Some(left)) {
                        return e;
                    }
                }
            }
        }
    }

    /// Has the interpreter run the instruction at RIP. `left`: what generated code left for. The end, if it faults.
    fn interpret(&mut self, program: &Program, left: Option<Left>) -> Option<End> {
        let mut s = self.area.state().clone();
        let count = s.gpr[1];
        let insn = program.insns.get(&s.rip).unwrap_or_else(|| panic!("{left:?} at {:#x}, where nothing is\n{program:x?}", s.rip));
        let before = s.clone();
        self.seen.interpreted += 1;
        match step(&mut s, &mut self.world, insn) {
            Err(e) => {
                self.seen.faults += 1;
                // The first instruction, whose count is still the program's.
                self.seen.parts += u64::from(
                    before.rip == program.order[0]
                        && count != self.count
                        && matches!(insn.opcode().1[0], 0xa4..=0xa7 | 0xaa | 0xab | 0xae | 0xaf),
                );
                if let Some(Left::Exception(own)) = left {
                    assert_eq!(own, e, "{insn:?}");
                    self.seen.exceptions += 1;
                }
                Some(End { state: failed(insn, s, before), fault: Some(e) })
            }
            Ok(ran) => {
                let fine = matches!(left, None | Some(Left::Interpret)) || held_back(&s, insn);
                assert!(fine, "{left:?} for {insn:?}, which doesn't fault");
                self.seen.strings_interpreted += u64::from((insn.rep() || insn.repne()) && ran != Step::Repeat);
                self.seen.calls_interpreted += u64::from(matches!(insn.op(), Op::Syscall | Op::Sysretq));
                *self.area.state() = s;
                None
            }
        }
    }
}

/// Whether an x87 store has just been held back by an exception: it touched no memory (SDM 1, 8.5.1), where generated
/// code looked for its page first.
fn held_back(s: &CpuState, insn: &Insn) -> bool {
    matches!(insn.opcode().1[0], 0xd8..=0xdf) && s.fpu.0[2] & 0x80 != 0
}

/// Whether an instruction is the interpreter's: it crosses into the next page, it changes the mode, is only for ring 0 or lets interrupts
/// in, or its operand is at a known place where an access can't be checked. Or a register numbers a bit of an operand at a known place that
/// doesn't fit a displacement, or from a 32-bit address, which wraps with the bit's distance in it.
fn refused(cpl: u8, insn: &Insn) -> bool {
    let crosses = |at: u64, len: u64, piece: u64| at % piece + len > piece;
    let known = |m: emu_x86dec::Mem| {
        let locked = insn.lock() || insn.op() == Op::Xchg;
        let far = [seg::FS, seg::GS].contains(&m.seg.number()) && i32::try_from(m.disp as i64).is_err();
        let size = u64::from(m.size);
        far || crosses(m.disp, size, 4096) || locked && crosses(m.disp, size, 64)
    };
    crosses(insn.pc(), insn.len() as u64, 4096)
        || matches!(insn.op(), Op::Stac | Op::Clac | Op::Swapgs | Op::Sysretq | Op::Cli | Op::Sti) && cpl != 0
        || insn.mem().filter(|m| m.base.is_none() && m.index.is_none()).is_some_and(known)
        || matches!(insn.opcode().1, [0x0f, 0xa3 | 0xab | 0xb3 | 0xbb, ..])
            && insn.mem().is_some_and(|m| {
                let flat = m.base.is_none() && m.index.is_none() && ![seg::FS, seg::GS].contains(&m.seg.number());
                m.addr_size == 4 || flat && i32::try_from(m.disp as i64).is_err()
            })
}

/// An instruction the generator takes.
fn instruction(r: &mut Random) -> Vec<u8> {
    if r.one_in(40) {
        // ldmxcsr and stmxcsr, off RSP or another register: one opcode of a great many, and the translator's own code for the
        // first takes the host's flags. `compare` has values for it in memory.
        let (to, reg) = ([0x44, 0x46][r.below(2) as usize], [0x10, 0x18][r.below(2) as usize]);
        let (sib, disp) = ((to & 7 == 4).then_some(0x24), 8 * r.below(8) as u8);
        return [0x0f, 0xae, to | reg].into_iter().chain(sib).chain([disp]).collect();
    }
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
            2 if r.one_in(4) => b.extend([0x0f, 0x38]),
            3 if r.one_in(6) => b.extend([0x0f, 0x3a]),
            // x87
            4 if r.one_in(5) => b.push(0xd8 | r.below(8) as u8),
            _ => {}
        }
        if b.last().is_none_or(|b| b & 0xf8 != 0xd8) {
            b.push(r.next() as u8);
        }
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
        let Ok(insn) = decode(&offered(), Mode::Bits64, &b, CODE) else { continue };
        b.truncate(insn.len());
        // An AMD CPU takes a misaligned operand, which Intel's and the interpreter refuse; `x86-diff` compares those.
        if insn.mem().is_some() && insn.form().cpuid_features().contains(&Feature::SHA) && amd() {
            continue;
        }
        if taken(&b) {
            return b;
        }
    }
}

/// Whether the generator takes an instruction.
fn taken(bytes: &[u8]) -> bool {
    let key = Key { pc: CODE, frame: CODE, mode: CodeMode(2 | CodeMode::SSE) };
    generate(HostCpu::default(), &offered(), &key, None, bytes, &mut Unit::default()).is_ok()
}

/// Three in a row that random programs hardly ever have: `sub` or `add` of two registers, a load that takes the host's flags,
/// and a stack access, before which they are computed again. What it does with them itself, the rest of the program sees.
fn put_back(r: &mut Random, parts: &mut [Vec<u8>]) {
    let at = r.below(parts.len() as u64 - 2) as usize;
    let to = [0, 1, 2, 3, 5, 6, 7][r.below(7) as usize];
    let load = [0, 1, 2, 3, 5, 7][r.below(6) as usize];
    let op = [0x01, 0x29][r.below(2) as usize];
    parts[at] = vec![0x48, op, 0xc0 | (r.below(8) as u8) << 3 | to];
    // mov load, [rsi]
    parts[at + 1] = vec![0x48, 0x8b, load << 3 | 6];
    // ldmxcsr, stmxcsr; add [rsp + x], eax; mov [rsp + x], eax; movaps xmm0, [rsp + x]; cmovz eax, [rsp + x]
    let own: [&[u8]; 6] =
        [&[0x0f, 0xae, 0x54], &[0x0f, 0xae, 0x5c], &[0x01, 0x44], &[0x89, 0x44], &[0x0f, 0x28, 0x44], &[0x0f, 0x44, 0x44]];
    parts[at + 2] = [own[r.below(6) as usize], &[0x24, 8 * r.below(8) as u8]].concat();
}

/// Accesses near each other off one register, most of them near the end of a page, with what computes and reads flags between them.
fn grouped(r: &mut Random, place: Place, s: &mut CpuState) -> Vec<Vec<u8>> {
    // rbx, rsp, rbp, rsi, r10, r12
    let base = [3, 4, 4, 5, 6, 10, 12][r.below(7) as usize];
    let reach = [40, 300, 700][r.below(3) as usize];
    if !r.one_in(6) {
        let page = place.data + 4096 * r.below(PAGES);
        let at = if r.one_in(3) { r.below(3000) } else { 4096 - r.below(reach + 60) };
        // Most of them where the end of the page may be among the accesses.
        s.gpr[base] = (page + at) & !(r.below(2) * 15);
    }
    // The prefix and opcode of accesses with a register, reads and writes; the last six take the host's flags or an aligned operand.
    const ACCESSES: [&[u8]; 22] = [
        &[0x48, 0x8b],
        &[0x48, 0x8b],
        &[0x8b],
        &[0x8a],
        &[0x0f, 0xb7],
        &[0x48, 0x89],
        &[0x48, 0x89],
        &[0x89],
        &[0x88],
        &[0x66, 0x89],
        &[0x48, 0x03],
        &[0x48, 0x01],
        &[0x48, 0x39],
        &[0x48, 0x0f, 0xc1],
        &[0xf0, 0x48, 0x0f, 0xc1],
        &[0x0f, 0x10],
        &[0x0f, 0x11],
        &[0x0f, 0x28],
        &[0x0f, 0x29],
        &[0x48, 0x11],
        &[0x48, 0x13],
        &[0x0f, 0x42],
    ];
    let access = |r: &mut Random| loop {
        let mut code = ACCESSES[r.below(ACCESSES.len() as u64) as usize].to_vec();
        // REX.B for r10 and r12, behind the older prefixes.
        if base > 7 {
            let at = code.iter().take_while(|b| [0x66, 0xf0].contains(b)).count();
            if code[at] & 0xf0 == 0x40 { code[at] |= 1 } else { code.insert(at, 0x41) }
        }
        let disp = r.below(reach) as i32 - if r.one_in(3) { reach as i32 / 2 } else { 0 };
        let disp = if r.one_in(3) { disp } else { disp & !7 };
        code.push(0x80 | (r.below(8) as u8) << 3 | base as u8 & 7);
        if base & 7 == 4 {
            code.push(0x24);
        }
        code.extend(disp.to_le_bytes());
        // Not ah to bh off rsp.
        if taken(&code) {
            break code;
        }
    };
    (0..2 + r.below(14))
        .map(|_| match r.below(16) {
            // cmp rax, rcx; add rdx, rdi; setb al; cmovz ecx, edx; adc eax, 1
            0 => vec![0x48, 0x39, 0xc8],
            1 => vec![0x48, 0x01, 0xfa],
            2 => vec![0x0f, 0x92, 0xc0],
            3 => vec![0x0f, 0x44, 0xca],
            4 => vec![0x83, 0xd0, 1],
            // push and pop of rax to rdi
            5 | 6 if base == 4 => vec![0x50 | r.below(8) as u8],
            7 if base == 4 => vec![0x58 | r.below(8) as u8],
            // sub rsp, 24; add rsp, 24; lea rsp, [rsp + 16]
            8 if base == 4 => {
                [&[0x48, 0x83, 0xec, 24][..], &[0x48, 0x83, 0xc4, 24], &[0x48, 0x8d, 0x64, 0x24, 16]][r.below(3) as usize].to_vec()
            }
            // add rbx, 8 and lea rsi, [rsi + 1], which are a base's or not
            8 => [&[0x48, 0x83, 0xc3, 8][..], &[0x48, 0x8d, 0x76, 1]][r.below(2) as usize].to_vec(),
            // stac and clac
            9 if s.cpl() == 0 && r.one_in(3) => vec![0x0f, 0x01, 0xca + r.below(2) as u8],
            // Any instruction at all, off other registers most of the time: groups at the same time, and others' entries.
            10 | 11 => instruction(r),
            _ => access(r),
        })
        .collect()
}

/// Puts jumps, calls and returns between the instructions, most of them to instructions. `twist`: some of the returns go this much
/// further than their call says.
fn joined(r: &mut Random, parts: &mut [Vec<u8>], start: u64, twist: Option<i32>) {
    let mut to = vec![None; parts.len()];
    for (part, to) in parts.iter_mut().zip(&mut to) {
        // jcc, jmp, call, ret, and a jump and a call by a register that holds an address in the program
        let bytes: &[u8] = match r.below(12) {
            0..=2 => &[0x0f, 0x80 | r.below(16) as u8, 0, 0, 0, 0],
            3 => &[0xe9, 0, 0, 0, 0],
            4 => &[0xe8, 0, 0, 0, 0],
            5 => &[0xc3],
            6 => &[0x48, 0x8d, 0x05, 0, 0, 0, 0, 0xff, 0xe0],
            7 => &[0x48, 0x8d, 0x05, 0, 0, 0, 0, 0xff, 0xd0],
            _ => continue,
        };
        *part = bytes.to_vec();
        *to = (bytes.len() > 1).then_some(r.next());
        if let Some(by) = twist.filter(|_| bytes.len() == 1 && r.one_in(2)) {
            *part = moved::twisted_return(by);
        }
    }
    let mut at = vec![start];
    for p in parts.iter() {
        at.push(at[at.len() - 1] + p.len() as u64);
    }
    for (n, part) in parts.iter_mut().enumerate() {
        let Some(pick) = to[n] else { continue };
        let target = at[(pick % at.len() as u64) as usize];
        let field = if part.len() == 9 { 3 } else { part.len() - 4 };
        let from = at[n] + field as u64 + 4;
        part[field..field + 4].copy_from_slice(&(target.wrapping_sub(from) as i32).to_le_bytes());
    }
}

/// Registers for SSE and x87: numbers near each other, zeros, denormals, infinities and NaNs. Each rounding mode, FTZ
/// and DAZ, and mostly every exception masked.
fn floats(r: &mut Random, image: &mut [u8; 512]) {
    let mut few = |one_in: u64| if r.one_in(one_in) { r.next() } else { 0 };
    let masks = (few(6), few(6));
    let control = 0x37f & !(masks.0 as u16 & 0x3f) | (r.next() as u16 & 0xf00);
    image[..2].copy_from_slice(&control.to_le_bytes());
    // TOP, and which registers hold something.
    image[2..4].copy_from_slice(&((r.below(8) as u16) << 11).to_le_bytes());
    image[4] = [0, 0xff, r.next() as u8][r.below(3) as usize];
    let mxcsr = 0x1f80 & !((masks.1 as u32 & 0x3f) << 7) | (r.below(4) as u32) << 13 | [0, 0, 0x8000, 0x40, 0x8040][r.below(5) as usize];
    image[24..28].copy_from_slice(&mxcsr.to_le_bytes());
    for at in (32..160).step_by(16) {
        let mantissa = [1 << 63, 1 << 63 | r.next(), 3 << 62, r.next(), 0][r.below(5) as usize];
        let exponent = [0x3fff, 0x3fff + r.below(70), 0x7fff, 0, r.next() & 0x7fff][r.below(5) as usize] as u16;
        image[at..at + 8].copy_from_slice(&mantissa.to_le_bytes());
        image[at + 8..at + 10].copy_from_slice(&(exponent | (r.next() as u16 & 0x8000)).to_le_bytes());
    }
    for at in (160..416).step_by(8) {
        let sign = r.next() & (1 << 63 | 1 << 31);
        let any = r.next();
        let value = match r.below(8) {
            0 => 0,
            1 => any,
            2 => (1.0 + any as f64 / 2f64.powi(60)).to_bits(),
            3 => [f64::INFINITY.to_bits(), 0x7ff8_0000_0000_0001, 0x7ff0_0000_0000_0001, any >> 12][(any & 3) as usize],
            4 => [0x7f80_0000_7f80_0001, 0x7fc0_0001_0000_0001, 0x0040_0000_007f_ffff, 0x7f7f_ffff_0080_0000][(any & 3) as usize],
            _ => 0x3f80_0000_3f80_0000 + (any & 0x03ff_ffff_03ff_ffff),
        };
        image[at..at + 8].copy_from_slice(&(value ^ sign).to_le_bytes());
    }
}

/// Has the operands at known places, relative to RIP or not, name data. A `nop` for one that can't reach it.
fn aimed(r: &mut Random, parts: &mut [Vec<u8>], start: u64, data: Range<u64>, mode: Mode) {
    let mut at = start;
    for part in parts {
        let here = |b: &[u8]| decode(&offered(), mode, b, at).ok();
        let old = here(part).expect("an instruction");
        if old.mem().is_some_and(|m| m.base.is_none() && m.index.is_none()) {
            let to = data.start + r.below(data.end - data.start);
            // Where its displacement is, is found by trying.
            let new = (1..old.len().saturating_sub(3)).find_map(|field| {
                [to.wrapping_sub(at + old.len() as u64), to].into_iter().find_map(|value| {
                    let mut b = part.clone();
                    b[field..field + 4].copy_from_slice(&(value as u32).to_le_bytes());
                    let same = |i: &Insn| i.op() == old.op() && i.len() == old.len() && i.mem().is_some_and(|m| m.disp == to);
                    here(&b).filter(same).map(|_| b)
                })
            });
            *part = new.unwrap_or_else(|| vec![0x90; old.len()]);
        }
        at += part.len() as u64;
    }
}

/// 64-bit code in ring 3 or 0, with registers that often point at data.
fn state(r: &mut Random, place: Place) -> CpuState {
    let mut s = CpuState::reset(true);
    let user = r.one_in(2);
    let dpl = if user { 3 << 5 } else { 0 };
    let data = Segment { selector: 0, attrs: 0xc093 | dpl, limit: u32::MAX, base: 0 };
    s.seg = [data; 6];
    s.seg[seg::CS] = Segment { attrs: 0xa09b | dpl, ..data };
    s.msr.efer = efer::LMA | efer::LME;
    s.cr0 = cr0::PE | cr0::PG | cr0::WP;
    s.cr4 = cr4::SMAP | cr4::OSFXSR | if r.one_in(8) { 0 } else { cr4::OSXMMEXCPT };
    floats(r, &mut s.fpu.0);
    s.rflags = rflags::ONE | rflags::IF | r.next() & rflags::ARITHMETIC | if !user && r.one_in(2) { rflags::AC } else { 0 };
    for reg in &mut s.gpr {
        *reg = match r.below(8) {
            0..=3 => place.data + r.below(PAGES * 4096),
            4 => r.below(80),
            5 => r.next(),
            6 => [0, 1, u64::MAX, 1 << 63, i64::MAX as u64, 0x7fff_ffff, 0x8000_0000, 0xffff_ffff][r.below(8) as usize],
            _ => place.data + 4096 - r.below(20),
        };
    }
    if !r.one_in(4) {
        s.gpr[4] = place.data + 4096 + 8 * r.below(400);
    }
    for n in [seg::FS, seg::GS] {
        s.seg[n].base = [place.data, place.data + 0x800, 0, place.data.wrapping_neg()][r.below(4) as usize];
    }
    s.rip = place.code;
    s
}

fn data(ram: &GuestRam) -> Vec<u8> {
    let mut all = vec![0; (PAGES as usize) << 12];
    ram.read(16 << 12, &mut all).expect("in RAM");
    all
}

/// Runs one program both ways and compares. The fault it ended with, if any.
fn compare(
    cpu: &mut Cpu,
    other: &mut World,
    place: Place,
    parts: &[Vec<u8>],
    start: &CpuState,
    fill: u64,
    random: &mut Random,
) -> Option<Exception> {
    differs(cpu, other, place, parts, start, fill, random).unwrap_or_else(|wrong| panic!("{wrong}"))
}

/// What generated code did wrong.
#[derive(Clone, Debug)]
enum Wrong {
    /// Another result than the interpreter's.
    Result(String),
    /// The right result in another way than blocks that were made where they ran.
    Way(String),
}

impl std::fmt::Display for Wrong {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let (Wrong::Result(s) | Wrong::Way(s)) = self;
        f.write_str(s)
    }
}

/// [`compare`], with what is wrong as an answer.
fn differs(
    cpu: &mut Cpu,
    other: &mut World,
    place: Place,
    parts: &[Vec<u8>],
    start: &CpuState,
    fill: u64,
    random: &mut Random,
) -> Result<Option<Exception>, Wrong> {
    (cpu.world.place, other.place) = (place, place);
    cpu.aim(place);
    let mut memory = Vec::new();
    let mut r = Random(fill);
    // Data that is often an address or small, like the registers, or two values for MXCSR.
    while memory.len() < (PAGES as usize) << 12 {
        let v = match r.below(5) {
            0 => place.data + r.below(PAGES * 4096),
            1 => r.below(256),
            2 => place.code,
            3 => 0x1f80_0000_1f80 | r.next() & 0xe07f_0000_e07f,
            _ => r.next(),
        };
        memory.extend(v.to_le_bytes());
    }
    if fill < ALIKE {
        memory.fill(fill as u8);
        for _ in 0..r.below(12) {
            let at = r.below(memory.len() as u64) as usize;
            memory[at] ^= 1 << r.below(8);
        }
    }
    other.user = start.cpl() == 3;
    let mut parts = parts;
    let (program, expect, undefined) = loop {
        other.ram.write(16 << 12, &memory).expect("in RAM");
        let program = Program::new(parts, start.rip, mode_of(start.code_mode()));
        match interpret(other, &program, start.clone()) {
            Ok((end, undefined)) => break (program, end, undefined),
            Err(0) => {
                cpu.aimed();
                return Ok(None);
            }
            // As many parts as are whole.
            Err(n) => {
                let end = program.order[n] - start.rip;
                let mut len = 0;
                parts = &parts[..parts
                    .iter()
                    .take_while(|p| {
                        len += p.len() as u64;
                        len <= end
                    })
                    .count()];
            }
        }
    };
    cpu.world.ram.write(16 << 12, &memory).expect("in RAM");
    cpu.settle();
    let (before, again) = (cpu.way(), Random(random.0));
    let got = cpu.run(&program, start, random);
    // A fault's handler finds RF set (SDM 3B 19.3.1.1), whether or not it was in the middle of a `rep`.
    // That moved blocks leave RF as others do is looked at below.
    let (but_rf, undefined) = (undefined, undefined | if expect.fault.is_some() { rflags::RF } else { 0 });
    let known = |s: &CpuState| {
        let mut s = CpuState { rflags: s.rflags & !undefined, ..s.clone() };
        // The x87's pointers to its last instruction and operand, which translated code has none of.
        s.fpu.0[6..24].fill(0);
        s
    };
    let show = || {
        let list: Vec<String> = parts.iter().map(|p| format!("{p:02x?}")).collect();
        format!("{place:x?} fill {fill:#x}\nfrom {:x?} flags {:#x}\n{}", start.gpr, start.rflags, list.join("\n"))
    };
    let wrong = |what: String| Err(Wrong::Result(format!("{what}\n{}\n{}", show(), cpu.origin())));
    if got.fault != expect.fault {
        return wrong(format!("fault {:x?}, not {:x?}", got.fault, expect.fault));
    }
    let short = |s: &CpuState| (s.rip, s.rflags & !undefined);
    if short(&got.state) != short(&expect.state) {
        return wrong(format!("RIP and flags {:x?}, not {:x?}", short(&got.state), short(&expect.state)));
    }
    for (n, (a, b)) in got.state.gpr.iter().zip(expect.state.gpr).enumerate() {
        if *a != b {
            return wrong(format!("register {n}: {a:#x}, not {b:#x}"));
        }
    }
    if known(&got.state) != known(&expect.state) {
        return wrong(format!("state {:x?}\nnot {:x?}", known(&got.state), known(&expect.state)));
    }
    let (a, b) = (data(&cpu.world.ram), data(&other.ram));
    let bytes: BTreeSet<usize> = (0..a.len()).filter(|&i| a[i] != b[i]).collect();
    if !bytes.is_empty() {
        return wrong(format!("memory at {bytes:x?}"));
    }
    if cpu.moving.is_some() {
        cpu.world.ram.write(16 << 12, &memory).expect("in RAM");
        if let Err(way) = cpu.same_way(before, &program, start, again, &got, but_rf) {
            return Err(Wrong::Way(format!("{way}\n{}\n{}", show(), cpu.origin())));
        }
    }
    cpu.aimed();
    Ok(got.fault)
}

/// `count` programs, or as many times that as `EMU_X86_PROGRAMS` says, for a longer look.
fn programs(cpu: &mut Cpu, seed: u64, count: u64, len: u64, jumps: bool) -> Seen {
    let times = std::env::var("EMU_X86_PROGRAMS").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
    let count = count * times;
    let mut other = World::new();
    for n in 0..count {
        let mut r = Random(seed ^ n.wrapping_mul(0x2545_f491_4f6c_dd1d));
        let mut parts: Vec<Vec<u8>> = (0..1 + r.below(len)).map(|_| instruction(&mut r)).collect();
        if cpu.moving.is_some() {
            moved::with_addresses(&mut r, &mut parts);
        }
        // Behind that, which would take them apart.
        if parts.len() > 2 && r.one_in(4) {
            put_back(&mut r, &mut parts);
        }
        let place = cpu.places[r.below(cpu.places.len() as u64) as usize];
        let mut start = state(&mut r, place);
        if r.one_in(4) {
            start.rip += 4096 - r.below(4 * len);
        }
        cpu.aim(place);
        if jumps {
            joined(&mut r, &mut parts, start.rip, cpu.twist());
        }
        aimed(&mut r, &mut parts, start.rip, place.data..place.data + PAGES * 4096, Mode::Bits64);
        let fill = r.next();
        compare(cpu, &mut other, place, &parts, &start, fill, &mut r);
    }
    println!("{:?}", cpu.seen);
    cpu.seen
}

#[test]
fn single_instructions_do_what_the_interpreter_does() {
    single_instructions(&mut Cpu::new());
}

fn single_instructions(cpu: &mut Cpu) {
    let seen = programs(cpu, 1, 20_000, 1, false);
    assert!(seen.faults > 1000 && seen.misses > 5000 && seen.exceptions > 10, "{seen:?}");
}

#[test]
fn programs_do_what_the_interpreter_does() {
    plain_programs(&mut Cpu::new());
}

fn plain_programs(cpu: &mut Cpu) {
    let seen = programs(cpu, 2, 8_000, 12, false);
    assert!(seen.faults > 1000, "{seen:?}");
}

#[test]
fn programs_with_jumps_do_what_the_interpreter_does() {
    programs_with_jumps(&mut Cpu::new());
}

fn programs_with_jumps(cpu: &mut Cpu) {
    let seen = programs(cpu, 3, 8_000, 16, true);
    assert!(seen.linked > 1_000 && seen.requests > 200 && seen.known > 1_000, "{seen:?}");
}

/// One check for several accesses. Its groups end at pages that are missing, read-only or another's, and at others that are there.
#[test]
fn groups_of_accesses_do_what_the_interpreter_does() {
    groups_of_accesses(&mut Cpu::new());
}

fn groups_of_accesses(cpu: &mut Cpu) {
    let mut other = World::new();
    for n in 0..20_000u64 {
        let mut r = Random(11 ^ n.wrapping_mul(0x2545_f491_4f6c_dd1d));
        let place = cpu.places[r.below(cpu.places.len() as u64) as usize];
        let mut start = state(&mut r, place);
        let mut parts = grouped(&mut r, place, &mut start);
        aimed(&mut r, &mut parts, start.rip, place.data..place.data + PAGES * 4096, Mode::Bits64);
        let fill = r.next();
        compare(cpu, &mut other, place, &parts, &start, fill, &mut r);
    }
    let unmade = cpu.area.unmade();
    println!("{:?}, {unmade} left to the interpreter by a host fault", cpu.seen);
    assert!(cpu.moving.is_some() || cpu.seen.covered > 20_000, "{:?}", cpu.seen);
    assert!(cpu.seen.alone > 2_000 && cpu.seen.alone_linked > 200, "{:?}", cpu.seen);
    assert!(cpu.seen.faults > 5_000 && unmade > 500, "{:?}, {unmade}", cpu.seen);
}

/// Instructions that may write no flags at all, between a compare and what reads its flags.
#[test]
fn a_shift_by_nothing_keeps_the_flags_before_it() {
    shifts_by_nothing(&mut Cpu::new());
}

fn shifts_by_nothing(cpu: &mut Cpu) {
    let mut other = World::new();
    let mut r = Random(4);
    // eax, dword ptr [rsi], and shld eax, edx: by cl.
    let shifts: [&[u8]; 4] = [&[0xd3, 0xe0], &[0xd3, 0x3e], &[0xd3, 0xd0], &[0x0f, 0xa5, 0xd0]];
    for shift in shifts {
        for count in [0, 1, 32, 33, 64] {
            for (a, b) in [(1, 1), (1, 2), (2, 1), (1 << 31, 1)] {
                let place = cpu.places[0];
                let mut s = state(&mut r, place);
                (s.gpr[0], s.gpr[1], s.gpr[2], s.gpr[3], s.gpr[6]) = (a, count, 5, b, place.data);
                // cmp eax, ebx; the shift; jz over mov edi, 1
                let parts = [vec![0x39, 0xd8], shift.to_vec(), vec![0x74, 5], vec![0xbf, 1, 0, 0, 0]];
                compare(cpu, &mut other, place, &parts, &s, 1, &mut r);
            }
        }
    }
}

/// `ldmxcsr` looks at the value with the host's flags. Those of a `sub` or an `add` that nothing has stored are put back there
/// for its record just before, when it uses the page that the last access did.
#[test]
fn ldmxcsr_leaves_the_flags_before_it() {
    ldmxcsr_and_flags(&mut Cpu::new());
}

fn ldmxcsr_and_flags(cpu: &mut Cpu) {
    let (mut other, place) = (World::new(), cpu.places[0]);
    let mut r = Random(9);
    let mut faults = 0;
    // sub rax, 8; add rax, rcx
    for maker in [vec![0x48, 0x83, 0xe8, 8], vec![0x48, 0x01, 0xc8]] {
        for a in [1, 8, 9, u64::MAX, 1 << 63] {
            for mxcsr in [0x1f80u32, 0x1_0000] {
                let mut s = state(&mut r, place);
                s.fpu.0[24..28].copy_from_slice(&0x1f80u32.to_le_bytes());
                (s.gpr[0], s.gpr[1], s.gpr[3], s.gpr[4]) = (a, 1, place.data, place.data + 0x1800);
                // mov dword ptr [rsp - 8], mxcsr; the maker; mov rdx, [rbx]; ldmxcsr [rsp - 8]; setz cl
                let put = [&[0xc7, 0x44, 0x24, 0xf8][..], &mxcsr.to_le_bytes()].concat();
                let load = [vec![0x48, 0x8b, 0x13], vec![0x0f, 0xae, 0x54, 0x24, 0xf8], vec![0x0f, 0x94, 0xc1]];
                let parts = [vec![put, maker.clone()], load.to_vec()].concat();
                let fault = compare(cpu, &mut other, place, &parts, &s, 1, &mut r);
                assert_eq!(fault, (mxcsr > 0xffff).then(|| Exception::protection(0)), "{mxcsr:#x}");
                faults += u32::from(fault.is_some());
            }
        }
    }
    assert_eq!(faults, 10);
}

/// Generated code looks for the page first, and leaves for it. What the CPU looks at before that is the fault all the same:
/// an operand that isn't aligned, and an x87 exception that waits.
#[test]
fn a_page_that_is_missing_is_not_the_first_fault() {
    missing_pages(&mut Cpu::new());
}

fn missing_pages(cpu: &mut Cpu) {
    let (mut other, place, misses) = (World::new(), cpu.places[0], cpu.seen.misses);
    let mut r = Random(10);
    let (missing, waits) = (place.data + 0x2000, 0x8084);
    let page = |at| Exception::page_fault(if at { 4 } else { 0 }, missing);
    for _ in 0..20 {
        // movaps xmm0, [rbx]; addps xmm0, [rbx]; movups xmm0, [rbx]; movq mm0, [rbx]; paddb mm0, [rbx]; fld dword ptr [rbx]
        let cases: [(&[u8], u64, u16, Option<Exception>); 9] = [
            (&[0x0f, 0x28, 0x03], 4, 0, Some(Exception::protection(0))),
            (&[0x0f, 0x58, 0x03], 4, 0, Some(Exception::protection(0))),
            (&[0x0f, 0x28, 0x03], 0, 0, None),
            (&[0x0f, 0x28, 0x03], 0, waits, None),
            (&[0x0f, 0x10, 0x03], 0, 0, None),
            (&[0x0f, 0x6f, 0x03], 0, 0, None),
            (&[0x0f, 0x6f, 0x03], 0, waits, Some(Exception::x87())),
            (&[0x0f, 0xfc, 0x03], 0, waits, Some(Exception::x87())),
            (&[0xd9, 0x03], 0, waits, Some(Exception::x87())),
        ];
        for (code, off, status, expect) in cases {
            let mut s = state(&mut r, place);
            s.gpr[3] = missing + off;
            // Division by zero, unmasked.
            s.fpu.0[..2].copy_from_slice(&0x37bu16.to_le_bytes());
            s.fpu.0[2..4].copy_from_slice(&status.to_le_bytes());
            let fault = compare(cpu, &mut other, place, &[code.to_vec()], &s, 1, &mut r);
            assert_eq!(fault, Some(expect.unwrap_or_else(|| page(s.cpl() == 3))), "{code:02x?} at {off} with {status:#x}");
        }
    }
    assert!(cpu.seen.misses - misses >= 180, "{:?}", cpu.seen);
}

/// Every way flags are made, with up to two instructions that keep them or lose what they could be had from, and
/// every way out of a block, where they are the host's again. Random programs seldom have the three together.
#[test]
fn flags_get_to_the_end_of_a_block() {
    flags_to_the_end(&mut Cpu::new());
}

fn flags_to_the_end(cpu: &mut Cpu) {
    // sub ax, 101h; sub eax, ebx; sub al, bl; add eax, ebx; add eax, 5; adc eax, ebx; cmp eax, ebx; cmp eax, 5;
    // test eax, ebx; and eax, ebx; inc eax; neg eax; shl eax, 3; sub r10, r11
    let makers: [&[u8]; 14] = [
        &[0x66, 0x2d, 1, 1],
        &[0x29, 0xd8],
        &[0x28, 0xd8],
        &[0x01, 0xd8],
        &[0x83, 0xc0, 5],
        &[0x11, 0xd8],
        &[0x39, 0xd8],
        &[0x83, 0xf8, 5],
        &[0x85, 0xd8],
        &[0x21, 0xd8],
        &[0xff, 0xc0],
        &[0xf7, 0xd8],
        &[0xc1, 0xe0, 3],
        &[0x4d, 0x29, 0xda],
    ];
    // Nothing; mov edi, [rsi]; mov [rsi], edi; mov edi, [rsp + 8]; push rdi; pop rdi; mov eax, edi; lea rbx, [rbx + 1];
    // cmovz edi, ebx; ldmxcsr [rsp - 8], which faults on some values; paddb mm0, mm1
    let between: [&[u8]; 11] = [
        &[],
        &[0x8b, 0x3e],
        &[0x89, 0x3e],
        &[0x8b, 0x7c, 0x24, 8],
        &[0x57],
        &[0x5f],
        &[0x89, 0xf8],
        &[0x48, 0x8d, 0x5b, 1],
        &[0x0f, 0x44, 0xfb],
        &[0x0f, 0xae, 0x54, 0x24, 0xf8],
        &[0x0f, 0xfc, 0xc1],
    ];
    // ret; ret 8; jmp [rsi + 16]; call [rsi + 16]; jmp rbp; call rbp; call, jmp and jz to what follows; mov [rdx], edi,
    // which faults
    let ends: [&[u8]; 10] = [
        &[0xc3],
        &[0xc2, 8, 0],
        &[0xff, 0x66, 16],
        &[0xff, 0x56, 16],
        &[0xff, 0xe5],
        &[0xff, 0xd5],
        &[0xe8, 0, 0, 0, 0],
        &[0xeb, 0],
        &[0x74, 0],
        &[0x89, 0x3a],
    ];
    let mut other = World::new();
    let mut r = Random(5);
    for maker in makers {
        for (first, second) in between.iter().flat_map(|a| between.iter().map(move |b| (a, b))) {
            for end in ends {
                for good in [true, false] {
                    let place = cpu.places[r.below(cpu.places.len() as u64) as usize];
                    let (target, data) = (if good { place.code } else { 1 << 47 }, place.data);
                    let mut s = state(&mut r, place);
                    (s.gpr[2], s.gpr[4], s.gpr[5], s.gpr[6]) =
                        (data + 0x2000, data + 0x1000 + 8 * r.below(400), target, data + 8 * r.below(400));
                    s.rip = place.code + 0x100;
                    let parts: Vec<Vec<u8>> = [maker, first, second, end].iter().filter(|p| !p.is_empty()).map(|p| p.to_vec()).collect();
                    let fill = r.next();
                    compare(cpu, &mut other, place, &parts, &s, fill, &mut r);
                }
            }
        }
    }
}

/// Into the kernel and back, with what decides it as it should be and otherwise.
#[test]
fn system_calls_do_what_the_interpreter_does() {
    system_calls(&mut Cpu::new());
}

fn system_calls(cpu: &mut Cpu) {
    let mut other = World::new();
    let mut r = Random(6);
    // cmp rax, rbx; sub ax, 101h; shl eax, 3; nothing
    let before: [&[u8]; 4] = [&[0x48, 0x39, 0xd8], &[0x66, 0x2d, 1, 1], &[0xc1, 0xe0, 3], &[]];
    // xor ebx, ebx; cmovc rdx, rbx and adc edi, edi, which show the flags; or r11d, a constant; or rcx, rsi
    let inside: [&[u8]; 5] = [&[0x31, 0xdb], &[0x48, 0x0f, 0x42, 0xd3], &[0x11, 0xff], &[0x41, 0x81, 0xcb], &[0x48, 0x09, 0xf1]];
    for _ in 0..20_000 {
        let place = cpu.places[r.below(cpu.places.len() as u64) as usize];
        let mut s = state(&mut r, place);
        s.rflags &= !rflags::AC;
        let maker = before[r.below(4) as usize];
        // syscall; pushfq's flags by setc, seto and sbb; jmp to the end
        let mut parts = vec![maker.to_vec(), vec![0x0f, 0x05], vec![0x0f, 0x90, 0xc0], vec![0x11, 0xdb], vec![0xeb, 0]];
        let user: usize = parts.iter().map(Vec::len).sum();
        for _ in 0..r.below(4) {
            let mut part = inside[r.below(5) as usize].to_vec();
            if part[..] == [0x41, 0x81, 0xcb] {
                let bits = [rflags::AC, rflags::RF, rflags::IF, rflags::OF, rflags::ARITHMETIC, rflags::VM, 0xffff_ffff & !rflags::TF];
                part.extend((bits[r.below(7) as usize] as u32).to_le_bytes());
            }
            parts.push(part);
        }
        if !r.one_in(4) {
            parts.push(vec![0x0f, 0x01, 0xf8]);
        }
        parts.push(vec![0x48, 0x0f, 0x07]);
        parts.retain(|p| !p.is_empty());
        let len: usize = parts.iter().map(Vec::len).sum();
        let jump = parts.iter().position(|p| p[0] == 0xeb).expect("the jump");
        parts[jump][1] = (len - user) as u8;
        // Mostly a small rsi, which leaves rcx canonical.
        s.gpr[6] = if r.one_in(8) { 1 << 60 } else { 0 };
        s.msr.efer |= if r.one_in(16) { 0 } else { efer::SCE };
        s.msr.lstar = if r.one_in(32) { 1 << 50 } else { place.code + user as u64 };
        s.msr.star = r.next();
        s.msr.sfmask = r.next() & rflags::DEFINED | if r.one_in(8) { 0 } else { rflags::AC | rflags::TF };
        s.msr.kernel_gs_base = r.next();
        s.cr0 |= if r.one_in(4) { cr0::TS } else { 0 };
        let fill = r.next();
        compare(cpu, &mut other, place, &parts, &s, fill, &mut r);
    }
    println!("{:?}", cpu.seen);
    assert!(cpu.seen.calls_interpreted < 10_000 && cpu.seen.faults > 100, "{:?}", cpu.seen);
}

/// What a kernel does around what must not be interrupted. The interpreter has few of them, and none of the pushes and pops.
#[test]
fn flags_saved_and_restored_around_cli_and_sti() {
    cli_and_sti(&mut Cpu::new());
}

fn cli_and_sti(cpu: &mut Cpu) {
    // pushfq; pop rbx; pop [rsp + 8]; pop [rsi]; cli; sti; sti; nop; sti and adc eax, ebx, which reads the flags; sti; hlt's place has a
    // load, which may leave; cmp rax, rbx; sub ax, 101h; shl eax, 3; popfq; sti before a pop, a jump and a return to where rbx says;
    // stac and clac, and both around a load
    let all: [&[u8]; 19] = [
        &[0x9d],
        &[0xfb, 0x5b],
        &[0xfb, 0x75, 0],
        &[0xfb, 0x53, 0xc3],
        &[0x0f, 0x01, 0xcb],
        &[0x0f, 0x01, 0xca],
        &[0x0f, 0x01, 0xcb, 0x48, 0x8b, 0x06, 0x0f, 0x01, 0xca],
        &[0x9c],
        &[0x5b],
        &[0x8f, 0x44, 0x24, 8],
        &[0x8f, 0x06],
        &[0xfa],
        &[0xfb, 0xfb],
        &[0xfb, 0x90],
        &[0xfb, 0x11, 0xd8],
        &[0xfb, 0x48, 0x8b, 0x06],
        &[0x48, 0x39, 0xd8],
        &[0x66, 0x2d, 1, 1],
        &[0xc1, 0xe0, 3],
    ];
    let mut other = World::new();
    let mut r = Random(8);
    for _ in 0..20_000 {
        let place = cpu.places[r.below(cpu.places.len() as u64) as usize];
        let mut s = state(&mut r, place);
        s.gpr[4] = place.data + 0x800 + 8 * r.below(200);
        s.gpr[6] = place.data + 8 * r.below(500);
        if r.one_in(3) {
            s.rflags &= !rflags::IF;
        }
        // What `popfq` may find. The rest of the data rarely is.
        s.gpr[3] = s.rflags
            ^ [0, rflags::IF, rflags::AC, rflags::TF, 3 << 12, rflags::DF, rflags::ID, rflags::RF][r.below(8) as usize]
            ^ r.next() & rflags::ARITHMETIC;
        s.rflags |= [0, rflags::DF, rflags::NT, 3 << 12, rflags::ID][r.below(5) as usize];
        let parts: Vec<Vec<u8>> = (0..1 + r.below(8)).map(|_| all[r.below(all.len() as u64) as usize].to_vec()).collect();
        let fill = r.next();
        compare(cpu, &mut other, place, &parts, &s, fill, &mut r);
    }
    println!("{:?}", cpu.seen);
}

/// `rep movs`, `rep stos`, `repe cmps` and `repne scas`: over the ends of pages, onto themselves, from and to pages that aren't there or may not be written, up and
/// down. And `bt` and its kind on memory by a register, near and far on both sides, and `mov` from a segment register.
#[test]
fn string_and_bit_instructions_do_what_the_interpreter_does() {
    strings_and_bits(&mut Cpu::new());
}

fn strings_and_bits(cpu: &mut Cpu) {
    let all: [&[u8]; 26] = [
        // repe cmps and repne scas of each size
        &[0xf3, 0xa6],
        &[0xf3, 0x66, 0xa7],
        &[0xf3, 0xa7],
        &[0xf3, 0x48, 0xa7],
        &[0xf2, 0xae],
        &[0xf2, 0x66, 0xaf],
        &[0xf2, 0xaf],
        &[0xf2, 0x48, 0xaf],
        // setp al, for flags in a register
        &[0x0f, 0x9a, 0xc0],
        &[0xf3, 0xa4],
        &[0xf3, 0x66, 0xa5],
        &[0xf3, 0xa5],
        &[0xf3, 0x48, 0xa5],
        &[0xf3, 0xaa],
        &[0xf2, 0x66, 0xab],
        &[0xf3, 0xab],
        &[0xf3, 0x48, 0xab],
        // cmp rcx, rsi, whose registers those change; adc eax, ebx, which reads the flags
        &[0x48, 0x39, 0xf1],
        &[0x11, 0xd8],
        // bt [rsi], rbx; bts [rsi + 8], ebx; lock btr [rsp + 8], r10; btc [rdi + rax * 8], r13
        &[0x48, 0x0f, 0xa3, 0x1e],
        &[0x0f, 0xab, 0x5e, 8],
        &[0xf0, 0x4c, 0x0f, 0xb3, 0x54, 0x24, 8],
        &[0x4c, 0x0f, 0xbb, 0x2c, 0xc7],
        // mov ecx, ss; mov [rsi], cs; mov r10w, ss
        &[0x8c, 0xd1],
        &[0x8c, 0x0e],
        &[0x66, 0x41, 0x8c, 0xd2],
    ];
    let mut other = World::new();
    let mut r = Random(9);
    for _ in 0..40_000 {
        let place = cpu.places[r.below(cpu.places.len() as u64) as usize];
        let mut s = state(&mut r, place);
        s.gpr[1] = [r.below(20), r.below(600), r.below(5000), r.next()][r.below(4) as usize];
        s.gpr[6] = place.data + r.below(PAGES * 4096);
        // Often over each other, or in the same entry of the TLB as nothing else is.
        s.gpr[7] = if r.one_in(3) { s.gpr[6].wrapping_add(r.below(64)).wrapping_sub(32) } else { place.data + r.below(PAGES * 4096) };
        if r.one_in(2) {
            (s.gpr[6], s.gpr[7]) = (s.gpr[6] & !7, s.gpr[7] & !7);
        }
        s.gpr[0] = r.below(400);
        for n in [3, 10, 13] {
            s.gpr[n] = [r.below(64), r.below(40_000), r.below(40_000).wrapping_neg(), r.next()][r.below(4) as usize];
        }
        if r.one_in(8) {
            s.rflags |= rflags::DF;
        }
        let parts: Vec<Vec<u8>> = (0..1 + r.below(5)).map(|_| all[r.below(all.len() as u64) as usize].to_vec()).collect();
        let fill = r.next();
        compare(cpu, &mut other, place, &parts, &s, fill, &mut r);
    }
    println!("{:?}", cpu.seen);
    assert!(cpu.seen.faults > 5000 && cpu.seen.misses > 10_000 && cpu.seen.parts > 500, "{:?}", cpu.seen);
    // Most are the generated code's from beginning to end.
    assert!(cpu.seen.strings_interpreted < 20_000 && cpu.seen.requests > 1000, "{:?}", cpu.seen);
}

/// `repe cmps` and `repne scas` over memory that is nearly all alike: to the count's end, to the first difference, and over the ends of pages
/// into ones that aren't there. The flags before them are in the CPU, in registers or lost, and after them something reads all of them.
#[test]
fn repeated_comparisons_do_what_the_interpreter_does() {
    let compares: [&[u8]; 8] = [
        &[0xf3, 0xa6],
        &[0xf3, 0x66, 0xa7],
        &[0xf3, 0xa7],
        &[0xf3, 0x48, 0xa7],
        &[0xf2, 0xae],
        &[0xf2, 0x66, 0xaf],
        &[0xf2, 0xaf],
        &[0xf2, 0x48, 0xaf],
    ];
    // shl rdx, 3; cmp rax, rcx; sub rbx, rcx; sub rcx, rsi; sub rbx, rbp and mov rdx, [rdx]; stc
    let sets: [&[&[u8]]; 6] = [
        &[&[0x48, 0xc1, 0xe2, 3]],
        &[&[0x48, 0x39, 0xc8]],
        &[&[0x48, 0x29, 0xcb]],
        &[&[0x48, 0x29, 0xf1]],
        &[&[0x48, 0x29, 0xeb], &[0x48, 0x8b, 0x12]],
        &[&[0xf9]],
    ];
    // pushfq; adc ebx, ebx; seta bl; setp bl; jecxz over inc ebx
    let reads: [&[&[u8]]; 5] =
        [&[&[0x9c]], &[&[0x11, 0xdb]], &[&[0x0f, 0x97, 0xc3]], &[&[0x0f, 0x9a, 0xc3]], &[&[0x67, 0xe3, 2], &[0xff, 0xc3]]];
    let (mut cpu, mut other) = (Cpu::new(), World::new());
    let mut r = Random(11);
    for n in 0..40_000 {
        let place = PLACES[r.below(PLACES.len() as u64) as usize];
        let mut s = state(&mut r, place);
        let fill = r.below(ALIKE);
        s.gpr[1] = [0, r.below(9), r.below(600), r.below(9000), r.next()][r.below(5) as usize];
        s.gpr[4] = place.data + 0x1800;
        for n in [2, 6, 7] {
            // Mostly in the first two pages, often near an end.
            let page = place.data + 4096 * [0, 0, 0, 1, 1, 3, r.below(PAGES)][r.below(7) as usize];
            s.gpr[n] = page + [r.below(4096), 4096 - r.below(40), 8 * r.below(512)][r.below(3) as usize];
        }
        // What a scan looks for: not what is everywhere, or what is.
        s.gpr[0] = if r.one_in(4) { u64::from(fill as u8) * 0x0101_0101_0101_0101 } else { u64::from(fill as u8 ^ 1 << r.below(8)) };
        if r.one_in(10) {
            s.rflags |= rflags::DF;
        }
        let own = compares[n % 8];
        let set = if r.one_in(4) { &[][..] } else { sets[r.below(6) as usize] };
        let read = reads[r.below(5) as usize];
        let parts: Vec<Vec<u8>> = set.iter().chain([&own]).chain(read).map(|p| p.to_vec()).collect();
        compare(&mut cpu, &mut other, place, &parts, &s, fill, &mut r);
    }
    println!("{:?}", cpu.seen);
    assert!(cpu.seen.faults > 2000 && cpu.seen.misses > 20_000 && cpu.seen.parts > 100, "{:?}", cpu.seen);
    assert!(cpu.seen.strings_interpreted < 10_000 && cpu.seen.requests > 1000, "{:?}", cpu.seen);
}

/// `jrcxz` and `jecxz`, which changes no flags and looks at half of the register.
#[test]
fn jumps_by_a_count_do_what_the_interpreter_does() {
    let (mut cpu, mut other) = (Cpu::new(), World::new());
    let mut r = Random(12);
    for jump in [&[0xe3, 2][..], &[0x67, 0xe3, 2]] {
        for count in [0, 1, 1 << 31, 1 << 32, 1 << 63, u64::MAX, u64::MAX << 32] {
            for place in PLACES.repeat(8) {
                let mut s = state(&mut r, place);
                s.gpr[1] = count;
                // sub eax, ebx; the jump, over inc edx; adc edx, edx
                let parts = [&[0x29, 0xd8][..], jump, &[0xff, 0xc2], &[0x11, 0xd2]].map(<[u8]>::to_vec);
                let before = cpu.seen.interpreted;
                compare(&mut cpu, &mut other, place, &parts, &s, r.next(), &mut Random(r.0));
                assert_eq!(cpu.seen.interpreted, before);
            }
        }
    }
}

/// Flags that a point has no name for, whose host copy a load's check lost, and then a bit whose address changes the host's: a fault there
/// shows the guest's.
#[test]
fn a_bit_that_faults_keeps_the_flags_before_it() {
    bits_that_fault(&mut Cpu::new());
}

fn bits_that_fault(cpu: &mut Cpu) {
    let mut other = World::new();
    let mut r = Random(10);
    // sub eax, 2bh; add rcx, rbx; sub rcx, rsi
    let sets: [&[u8]; 3] = [&[0x83, 0xe8, 0x2b], &[0x48, 0x01, 0xd9], &[0x48, 0x29, 0xf1]];
    // btr [r15], rax; bts [r15], eax; btc [r15], rcx; bt [r15], rax
    let bits: [&[u8]; 4] = [&[0x49, 0x0f, 0xb3, 0x07], &[0x41, 0x0f, 0xab, 0x07], &[0x49, 0x0f, 0xbb, 0x0f], &[0x49, 0x0f, 0xa3, 0x07]];
    for (set, bit) in sets.iter().flat_map(|s| bits.iter().map(move |b| (s, b))) {
        for _ in 0..200 {
            let place = cpu.places[r.below(cpu.places.len() as u64) as usize];
            let mut s = state(&mut r, place);
            (s.gpr[0], s.gpr[1]) = (r.below(256), r.below(256));
            (s.gpr[3], s.gpr[6]) = (r.below(256), r.below(256));
            // mov rdx, [rdi], which is there, and page 2, which isn't.
            (s.gpr[7], s.gpr[15]) = (place.data + 8 * r.below(500), place.data + 2 * 4096 + 2048);
            let faults = cpu.seen.faults;
            let parts = [set.to_vec(), vec![0x48, 0x8b, 0x17], bit.to_vec()];
            compare(cpu, &mut other, place, &parts, &s, r.next(), &mut Random(r.0));
            assert!(cpu.seen.faults > faults);
        }
    }
}

/// As many instructions as a block may have, and more.
#[test]
fn long_blocks_do_what_the_interpreter_does() {
    long_blocks(&mut Cpu::new());
}

fn long_blocks(cpu: &mut Cpu) {
    // push rax and pop rdx; mov ecx, [rsi]; add [rsi + 8], rcx; inc edi; adc ebx, eax; imul ecx, edi; cmp eax, ecx;
    // cmovb ebx, edi; mov r10d, ebx; xor r11, r10; mov [rsp - 16], r11; lea rax, [rax + rcx*4]; shl edx, cl; mov eax, [rip + ..]
    let safe: [&[u8]; 14] = [
        &[0x50, 0x5a],
        &[0x8b, 0x0e],
        &[0x48, 0x01, 0x4e, 8],
        &[0xff, 0xc7],
        &[0x11, 0xc3],
        &[0x0f, 0xaf, 0xcf],
        &[0x39, 0xc8],
        &[0x0f, 0x42, 0xdf],
        &[0x41, 0x89, 0xda],
        &[0x4d, 0x31, 0xd3],
        &[0x4c, 0x89, 0x5c, 0x24, 0xf0],
        &[0x48, 0x8d, 0x04, 0x88],
        &[0xd3, 0xe2],
        &[0x8b, 0x05, 0, 0, 0, 0],
    ];
    let mut other = World::new();
    let mut r = Random(6);
    for place in cpu.places.repeat(100) {
        let mut s = state(&mut r, place);
        (s.gpr[4], s.gpr[6]) = (place.data + 0x1800, place.data + r.below(4000));
        let picked: Vec<&[u8]> = (0..60 + r.below(100)).map(|_| safe[r.below(14) as usize]).collect();
        // push and pop are two.
        let mut parts: Vec<Vec<u8>> =
            picked.iter().flat_map(|p| if p[0] == 0x50 { p.chunks(1).collect() } else { vec![*p] }).map(<[u8]>::to_vec).collect();
        aimed(&mut r, &mut parts, s.rip, place.data..place.data + 0x1ffc, Mode::Bits64);
        let fill = r.next();
        compare(cpu, &mut other, place, &parts, &s, fill, &mut r);
    }
    assert!(cpu.seen.full > 100, "{:?}", cpu.seen);
}

/// A callee that changes the mode its caller was translated for: `stac` or `clac` before its return. What the caller
/// does next, to a page of the user's, is allowed only after one of them.
#[test]
fn a_return_into_a_block_of_another_mode() {
    returns_to_another_mode(&mut Cpu::new());
}

fn returns_to_another_mode(cpu: &mut Cpu) {
    let mut other = World::new();
    let mut r = Random(7);
    for place in cpu.places.repeat(40) {
        for (change, back) in [(0xcb, 0xca), (0xca, 0xcb), (0xcb, 0xcb)] {
            let mut s = state(&mut r, place);
            while s.cpl() != 0 {
                s = state(&mut r, place);
            }
            (s.gpr[3], s.gpr[4]) = (3, place.data + 0x1800);
            (s.gpr[6], s.gpr[7]) = (place.data, place.data + 0x4000 + 8 * r.below(500));
            // call f; mov eax, [rdi]; add [rdi + 4], eax; clac or stac; dec ebx; jne to the call; jmp to the end;
            // f: mov ecx, [rsi]; stac or clac; ret
            let parts: [&[u8]; 10] = [
                &[0xe8, 14, 0, 0, 0],
                &[0x8b, 0x07],
                &[0x01, 0x47, 4],
                &[0x0f, 0x01, back],
                &[0xff, 0xcb],
                &[0x75, 0xef],
                &[0xeb, 6],
                &[0x8b, 0x0e],
                &[0x0f, 0x01, change],
                &[0xc3],
            ];
            let fill = r.next();
            compare(cpu, &mut other, place, &parts.map(<[u8]>::to_vec), &s, fill, &mut r);
        }
    }
    assert!(cpu.seen.another_mode > 100, "{:?}", cpu.seen);
}

/// Every locked access near the end of a cache line. The interpreter gets those that cross it, and no others.
#[test]
fn a_locked_access_across_a_cache_line_is_the_interpreters() {
    locked_accesses(&mut Cpu::new());
}

fn locked_accesses(cpu: &mut Cpu) {
    let mut other = World::new();
    let mut r = Random(8);
    // add, adc, bts by 3, cmpxchg, xadd, not, and xchg without a prefix: the opcode and its digit or register.
    let kinds: [(&[u8], u8, &[u8]); 7] = [
        (&[0x01], 0, &[]),
        (&[0x11], 0, &[]),
        (&[0x0f, 0xba], 5, &[3]),
        (&[0x0f, 0xb1], 1, &[]),
        (&[0x0f, 0xc1], 1, &[]),
        (&[0xf7], 2, &[]),
        (&[0x87], 1, &[]),
    ];
    for &place in cpu.places {
        for (opcode, reg, imm) in kinds {
            for (size, prefix) in [(2, &[0x66][..]), (4, &[]), (8, &[0x48])] {
                // [rsi], [rsp], and relative to RIP
                for rm in [&[0x06][..], &[0x04, 0x24], &[0x05, 0, 0, 0, 0]] {
                    for offset in 52..68 {
                        let lock: &[u8] = if opcode == [0x87] { &[] } else { &[0xf0] };
                        let mut code = [lock, prefix, opcode, rm, imm].concat();
                        let modrm = lock.len() + prefix.len() + opcode.len();
                        code[modrm] |= reg << 3;
                        let mut s = state(&mut r, place);
                        let at = place.data + 64 * r.below(50) + offset;
                        (s.gpr[4], s.gpr[6]) = (at, at);
                        if rm.len() == 5 {
                            let Ok(away) = i32::try_from(at.wrapping_sub(s.rip + code.len() as u64) as i64) else { continue };
                            code[modrm + 1..modrm + 5].copy_from_slice(&away.to_le_bytes());
                        }
                        let (before, fill) = (cpu.seen.interpreted, r.next());
                        compare(cpu, &mut other, place, &[code.clone()], &s, fill, &mut r);
                        let crosses = offset % 64 + size > 64;
                        assert_eq!(cpu.seen.interpreted - before, u64::from(crosses), "{code:02x?} at {offset} in a line");
                    }
                }
            }
        }
    }
}

/// Pages for the measurements: 16 of them in a row, all there.
const WIDE: u64 = 0x7f00_0010_0000;

/// Runs `source` in ring 3 until it asks for the interpreter, linked and with every page there. Nanoseconds.
fn speed(source: &[u8], gpr: &[(usize, u64)]) -> f64 {
    let mut cpu = Cpu::new();
    let mut r = Random(1);
    let mut s = state(&mut r, LOW);
    while s.cpl() != 3 {
        s = state(&mut r, LOW);
    }
    for &(n, v) in gpr {
        s.gpr[n] = v;
    }
    // Everything masked, 1.0 in every XMM register's lanes and in the x87's.
    s.fpu.0.fill(0);
    s.fpu.0[..2].copy_from_slice(&0x37fu16.to_le_bytes());
    s.fpu.0[4] = 0xff;
    s.fpu.0[24..28].copy_from_slice(&0x1f80u32.to_le_bytes());
    s.fpu.0[32..160].as_chunks_mut::<16>().0.iter_mut().for_each(|r| r[7..10].copy_from_slice(&[0x80, 0xff, 0x3f]));
    s.fpu.0[160..416].as_chunks_mut::<4>().0.iter_mut().for_each(|r| *r = 1f32.to_le_bytes());
    for n in 0..16u64 {
        // A chain through the pages, at another place in each.
        let (at, next) = (n * 4096 + n * 64, (n + 1) % 16);
        cpu.world.ram.write((32 << 12) + at, &(WIDE + next * 4096 + next * 64).to_le_bytes()).expect("in RAM");
    }
    let mode = s.code_mode();
    let mut found: HashMap<u64, Block> = HashMap::new();
    let code = Page { frame: CODE, size: Size::Small, writable: false, user: true, no_execute: false, global: false, dirty: false };
    let mut best = f64::MAX;
    for _ in 0..12 {
        cpu.area.reset_returns();
        *cpu.area.state() = s.clone();
        let start = std::time::Instant::now();
        let mut from = None;
        loop {
            let rip = cpu.area.registers().rip;
            if source[(rip - CODE) as usize] == 0xf4 {
                break;
            }
            let key = Key { pc: rip, frame: CODE, mode };
            let block = *found.entry(rip).or_insert_with(|| cpu.translate(key, &source[(rip - CODE) as usize..]).expect("a block"));
            if let Some(exit) = from.take() {
                cpu.link(exit, block);
            }
            cpu.area.set_page(&key, entry(rip, 0, code), PageId(NUMBER));
            cpu.area.set_jump(&key, block);
            let mut left = cpu.area.run(&cpu.code, &cpu.memory, &cpu.table, block);
            while let Left::Miss { va, .. } = left {
                let frame = (((va - WIDE) >> 12) + 32) << 12;
                let p = Page { frame, size: Size::Small, writable: true, user: true, no_execute: true, global: false, dirty: true };
                cpu.area.insert(va, entry(va, 0, p), cpu.memory.page(frame).expect("RAM"), true);
                left = cpu.area.resume(&cpu.code, &cpu.memory, &cpu.table).expect("where the miss was");
            }
            match left {
                Left::NoBlock { from: exit } => from = exit,
                Left::Interpret => break,
                _ => panic!("{left:?}"),
            }
        }
        best = best.min(start.elapsed().as_nanos() as f64);
    }
    best
}

/// Nanoseconds of one cycle: a chain of dependent adds.
fn cycle() -> f64 {
    let one = || {
        let start = std::time::Instant::now();
        // SAFETY: registers only.
        unsafe {
            std::arch::asm!("2:", ".rept 100", "add rax, rdx", ".endr", "dec rcx", "jnz 2b",
                inout("rcx") 100_000u64 => _, inout("rax") 0u64 => _, in("rdx") 1u64);
        }
        start.elapsed().as_nanos() as f64 / 10_000_000.0
    };
    (0..9).map(|_| one()).fold(f64::MAX, f64::min)
}

#[test]
#[ignore = "a measurement"]
fn speed_of_generated_code() {
    let info = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let name = info.lines().find(|l| l.starts_with("model name")).unwrap_or("unknown");
    println!("{name}, {:.3} ns a cycle", cycle());
    const TURNS: u64 = 100_000;
    // What it does each turn, how many of them, then sub rbp, 1; jne; hlt.
    let looped = |what: &str, body: &[u8], many: u64, unit: &str| {
        let mut code = body.to_vec();
        code.extend([0x48, 0x83, 0xed, 1, 0x0f, 0x85]);
        code.extend((-(code.len() as i32 + 4)).to_le_bytes());
        code.push(0xf4);
        let ns = speed(&code, &[(5, TURNS), (0, WIDE), (6, WIDE), (3, 0), (4, WIDE + 2048)]) / (TURNS * many) as f64;
        println!("{what}\t{ns:.2} ns\t{:.1} cycles {unit}", ns / cycle());
    };
    let load = |reg: u8, slot: u8| [0x48, 0x8b, 0x44 | reg << 3, 0x1e, slot * 8];
    looped("an empty loop: subtract, poll, branch", &[], 1, "a turn");
    looped("dependent loads", &[0x48, 0x8b, 0x00].repeat(16), 16, "a load");
    // On to another page each turn: lea ebx, [rbx + 4160]; movzx ebx, bx
    let on: [u8; 9] = [0x8d, 0x9b, 0x40, 0x10, 0, 0, 0x0f, 0xb7, 0xdb];
    let one: Vec<u8> = [0u8, 1, 2, 7, 0, 1, 2, 7].iter().zip(0..).flat_map(|(r, n)| load(*r, n)).chain(on).collect();
    looped("eight independent loads of a line", &one, 8, "a load");
    // The same with a compare before each, whose flags nobody reads.
    let one: Vec<u8> = (0..8).flat_map(|n| [vec![0x48, 0x39, 0xd1], load(2, n).to_vec()].concat()).chain(on).collect();
    looped("eight independent loads, each behind a compare", &one, 8, "a load");
    let one: Vec<u8> = (0..8)
        .flat_map(|n| {
            let mut b = load(2, n);
            b[1] = 0x89;
            b
        })
        .chain(on)
        .collect();
    looped("eight stores to a line", &one, 8, "a store");
    // add [rsi+rbx+8n], rdx
    let one: Vec<u8> = (0..8)
        .flat_map(|n| {
            let mut b = load(2, n);
            b[1] = 0x01;
            b
        })
        .chain(on)
        .collect();
    looped("eight adds to memory", &one, 8, "an add");
    // The same with a lock, and with one on bytes, which can't cross a line and aren't looked at.
    for (what, opcode) in [("eight locked adds of 8 bytes", 0x01), ("eight locked adds of a byte", 0x00)] {
        let one: Vec<u8> = (0..8).flat_map(|n| [0xf0, 0x48, opcode, 0x54, 0x1e, n * 8]).chain(on).collect();
        looped(what, &one, 8, "an add");
    }
    looped("push and pop", &[0x50, 0x5a].repeat(8), 8, "a pair");
    // mov rdx, [rsp + 8n]
    let one: Vec<u8> = (0..8).flat_map(|n| [0x48, 0x8b, 0x54, 0x24, n * 8]).collect();
    looped("loads from the stack", &one, 8, "a load");
    // The same instructions, sixteen a turn, in a loop of the test's own: what they cost without a translator.
    macro_rules! native {
        ($insns:literal) => {{
            let one = || {
                let start = std::time::Instant::now();
                // SAFETY: registers only, all of them named.
                unsafe {
                    std::arch::asm!("fninit", "fld1", "fld1", "2:", ".rept 16", $insns, ".endr", "dec rcx", "jnz 2b", "fninit",
                        inout("rcx") TURNS => _, inout("xmm0") 0f64 => _, inout("xmm1") 0f64 => _,
                        out("st(0)") _, out("st(1)") _, out("st(2)") _, out("st(3)") _,
                        out("st(4)") _, out("st(5)") _, out("st(6)") _, out("st(7)") _);
                }
                start.elapsed().as_nanos() as f64 / (TURNS * 16) as f64
            };
            let ns = (0..9).map(|_| one()).fold(f64::MAX, f64::min);
            println!("natively\t{ns:.2} ns\t{:.1} cycles each: {}", ns / cycle(), $insns);
        }};
    }
    looped("addps xmm0, xmm1", &[0x0f, 0x58, 0xc1].repeat(16), 16, "each");
    native!("addps xmm0, xmm1");
    looped("pshufb xmm0, xmm1", &[0x66, 0x0f, 0x38, 0x00, 0xc1].repeat(16), 16, "each");
    native!("pshufb xmm0, xmm1");
    looped("fadd st, st(1)", &[0xd8, 0xc1].repeat(16), 16, "each");
    native!("fadd st, st(1)");
    if sha_aes() {
        looped("aesenc xmm0, xmm1", &[0x66, 0x0f, 0x38, 0xdc, 0xc1].repeat(16), 16, "each");
        native!("aesenc xmm0, xmm1");
        looped("sha256rnds2 xmm1, xmm0", &[0x0f, 0x38, 0xcb, 0xc8].repeat(16), 16, "each");
        native!("sha256rnds2 xmm1, xmm0, xmm0");
    }
    // movups and addps xmm2, [rsi+rbx+8n]
    for (what, opcode) in [("eight movups loads", 0x10), ("eight movups stores", 0x11), ("eight dependent addps from memory", 0x58)] {
        let one: Vec<u8> = (0..8).flat_map(|n| [0x0f, opcode, 0x54, 0x1e, n * 16]).chain(on).collect();
        looped(what, &one, 8, "each");
    }
    // call the ret behind the jump over it
    looped("call and ret", &[0xeb, 1, 0xc3, 0xe8, 0xfa, 0xff, 0xff, 0xff], 1, "a turn");
}
