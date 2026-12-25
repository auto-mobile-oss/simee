//! Generated code as an engine: `emu-x86gen`'s blocks, run by `emu-x86run`. A fault, an access that generated code leaves
//! to the interpreter, and an instruction that crosses a page take the interpreter's answer.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use emu_hvf::GuestRam;
use emu_x86cache::{Block, BlockId};
use emu_x86cpu::{CodeMode, CpuModel, CpuState, Exception, rflags, seg, vector};
use emu_x86dec::{Insn, Mode, Op, decode};
use emu_x86gen::{HostCpu, Key, Point, Unit, generate, shared_key};
use emu_x86interp::{By, Env, Flush, Random, step};
use emu_x86run::{Area, Blocks, CodeMemory, Left, Memory, Vector};
use emu_x86walk::tlb::entry;
use emu_x86walk::{Access, Operation, Outcome as Walk, Page, physical, walk};
use simee_emu_x86diff::case::Case;
use simee_emu_x86diff::engine::Engine;
use simee_emu_x86diff::forms::{NOT_GENERATED, cpu_model, offered};
use simee_emu_x86diff::layout::{self, PAGE, Ram};
use simee_emu_x86diff::outcome::{End, Outcome, Slot};

use crate::knows;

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

    fn update(
        &mut self,
        s: &CpuState,
        at: u64,
        by: By,
        size: usize,
        _: bool,
        f: &mut dyn FnMut(u128) -> Option<u128>,
    ) -> Result<(), Exception> {
        let access = Access { kind: Operation::Write, by };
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
    fn set_tsc_offset(&mut self, _: u64) {
        unreachable!()
    }
    fn random(&mut self, _: Random) -> Option<u64> {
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

/// Room for one case's blocks, which are translated for it alone.
const CODE: u32 = 1 << 20;

pub struct Generated {
    area: Area,
    code: CodeMemory,
    memory: Memory,
    machine: Machine,
    slot: Slot,
    table: Table,
    next: u32,
    /// User code gets blocks for every address where it can.
    shared: bool,
    /// How many such there were.
    made_shared: u64,
}

impl Generated {
    pub fn new() -> Generated {
        let ram = Arc::new(GuestRam::new(0, layout::ram_len(1)).expect("RAM"));
        let mut memory = Physical(ram.clone());
        layout::build(&mut memory, 1);
        let mut area = Area::new(&offered()).expect("an area");
        // None waits here, so a `popfq` that sets IF is generated code's.
        area.hold_interrupt(false);
        Generated {
            area,
            code: CodeMemory::new(CODE).expect("code memory"),
            memory: Memory::new(ram),
            machine: Machine { memory, model: cpu_model(40), vector: Vector::new(&offered()).expect("stub memory") },
            slot: Slot::new(0),
            table: Table::default(),
            next: 0,
            shared: false,
            made_shared: 0,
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
        let mut found: HashMap<Key, Block> = HashMap::new();
        for _ in 0..10_000 {
            let s = self.area.registers().clone();
            let (insn, _, page) = match self.fetch(&s) {
                Ok(it) => it,
                Err(e) => return self.fault(e),
            };
            if insn.op() == Op::Int3 {
                self.area.registers_mut().rip = insn.next_pc();
                return End::Vector { vector: vector::BP, code: None, address: None };
            }
            // `popfq` turned one of these on. A single step traps after the instruction that began with it (SDM 3A 19.3.1.4).
            let trap = s.rflags & rflags::TF != 0;
            if trap || s.code_mode().has(CodeMode::ALIGN) {
                match self.step(&insn) {
                    Some(e) => return self.fault(e),
                    // A trap's frame has no RF.
                    None if trap => return End::Vector { vector: vector::DB, code: None, address: None },
                    None => continue,
                }
            }
            let key = Key { pc: s.rip, frame: s.rip & !(PAGE - 1), mode: s.code_mode() };
            let mut unit = Unit::default();
            let shared = shared_key(&key).filter(|_| self.shared);
            let mut made = |key: &Key| generate(HostCpu::default(), &offered(), key, Some(1), &page, &mut unit).is_ok();
            let known = found.contains_key(&key);
            let in_table = if known { None } else { shared.filter(|k| made(k)).or_else(|| made(&key).then_some(key)) };
            if let Some(name) = in_table {
                self.made_shared += u64::from(name != key);
                self.code.write(self.next, &unit.code);
                let mut blocks = self.table.0.lock().unwrap();
                found.insert(key, Block { id: BlockId(blocks.len() as u32), entry: self.next });
                blocks.push((self.next, name, unit.points));
                self.next += (unit.code.len() as u32).next_multiple_of(16);
            }
            let Some(&block) = found.get(&key) else {
                // One that crosses into the next page is the interpreter's too, if it isn't among those listed.
                if crate::left(&insn).is_some() || insn.len() <= page.len() {
                    return End::Unsupported(format!("{NOT_GENERATED}{:?}", insn.form()));
                }
                match self.step(&insn) {
                    Some(e) => return self.fault(e),
                    None => continue,
                }
            };
            // The next instruction turns it off, and blocks don't: after one iteration that the interpreter made it is on.
            self.area.registers_mut().rflags &= !rflags::RF;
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
                    Err(e) => return self.fault(e),
                };
                // The first instruction the generator doesn't know, behind ones it does.
                let known = knows(&Key { pc: rip, ..key }, &bytes[..insn.len()]);
                if left == Left::Interpret && !known {
                    continue;
                }
                if let Some(e) = self.step(&insn) {
                    assert!(!matches!(left, Left::Exception(own) if own != e), "{left:?}, not {e:?}");
                    return self.fault(e);
                }
                assert!(left == Left::Interpret || held_back(self.area.state(), &insn), "{left:?} for {insn:?}, which doesn't fault");
            }
        }
        End::Hang
    }

    /// The frame of a fault has RF set (SDM 3A 19.3.1.1).
    fn fault(&mut self, e: Exception) -> End {
        self.area.state().rflags |= rflags::RF;
        End::Vector { vector: e.vector, code: e.code, address: e.address }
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
            emulated: false,
        }
    }
}

impl Engine for Generated {
    fn name(&self) -> String {
        "generated code".into()
    }

    fn run(&mut self, cases: &[Case]) -> Vec<Outcome> {
        let one = |c| {
            self.shared = false;
            let own = self.one(c);
            self.shared = true;
            let shared = self.one(c);
            assert_eq!(
                own,
                shared,
                "a block for every address differs: {:02x?}",
                c.instructions().iter().map(Insn::bytes).collect::<Vec<_>>()
            );
            own
        };
        let all = cases.iter().map(one).collect();
        eprintln!("{} blocks for every address so far", self.made_shared);
        all
    }
}
