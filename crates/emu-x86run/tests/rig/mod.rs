//! A vCPU, guest RAM and blocks written by hand, for the tests of the runtime.
#![allow(dead_code, unused_macros, unused_imports)]

use std::sync::{Arc, Mutex};

use emu_hvf::GuestRam;
use emu_x86cache::{Block, BlockId, Cache, Grace, Inside, Patch};
use emu_x86cpu::CodeMode;
use emu_x86dec::Model;
use emu_x86gen::{FlagsAt, HostCpu, Key, Point, Unit, area, generate};
use emu_x86walk::tlb::{Entry, entry};
use emu_x86walk::{Access, Page, Size};
use simee_emu_x86run::{Area, Blocks, CodeMemory, Left, Memory, Remote};

pub const KERNEL: CodeMode = CodeMode(2 | CodeMode::FLAT);
pub const KERNEL_BOTH: CodeMode = CodeMode(2 | CodeMode::FLAT | CodeMode::USER_PAGES);
pub const USER: CodeMode = CodeMode(2 | (3 << 2) | CodeMode::FLAT);
/// Where the blocks say they were translated from.
pub const PC: u64 = 0x40_1000;

/// The bytes of a block. The assembler makes them here, where they are jumped over.
macro_rules! code {
    ($($line:expr),+ $(,)? $(; $($name:ident = $value:expr),+ $(,)?)?) => {{
        let (start, end): (*const u8, *const u8);
        // SAFETY: takes the addresses of two labels and jumps over what is between them.
        unsafe {
            std::arch::asm!(
                "lea {start}, [rip + 990f]", "lea {end}, [rip + 991f]", "jmp 991f",
                ".p2align 4", "990:", $($line,)+ "991:",
                start = out(reg) start, end = out(reg) end,
                $($($name = const $value,)+)?
            );
            std::slice::from_raw_parts(start, end.offset_from(start) as usize)
        }
    }};
}
pub(crate) use code;

/// A `nop` with a number in it, to find a place in a block by.
macro_rules! mark {
    ($n:literal) => {
        concat!(".byte 0x0f, 0x1f, 0x40, ", $n)
    };
}
pub(crate) use mark;

/// Where `mark!(n)` is.
pub fn at_mark(code: &[u8], n: u8) -> u32 {
    code.windows(4).position(|w| w == [0x0f, 0x1f, 0x40, n]).expect("the mark") as u32
}

/// The offset of the first displacement at or after `mark!(n)` in a `jmp rel32` or `call rel32` right behind it.
pub fn displacement_after(code: &[u8], n: u8) -> u32 {
    let at = at_mark(code, n) + 4;
    assert!(matches!(code[at as usize], 0xe8 | 0xe9), "a jump of 5 bytes behind mark {n}");
    at + 1
}

/// The check of the design's section 2 for the address in rcx, for user code. The access is `$access`, at [r10 + r11].
macro_rules! check {
    ($table:literal, $tag:literal, $limit:literal, $word:literal, $access:literal) => {
        concat!(
            "mov r10, rcx\n mov r11, r10\n shr r11, 7\n and r11d, 0x3fe0\n",
            "xor r10, gs:[r11 + {",
            $table,
            "} + ",
            $tag,
            "]\n cmp r10, ",
            $limit,
            "\n ja 801f\n",
            "mov r11, gs:[r11 + {",
            $table,
            "} + 16]\n",
            "802: ",
            $access,
            "\n jmp 803f\n",
            "801: mov r10, rcx\n mov r11d, {",
            $word,
            "}\n call qword ptr gs:[{MISS}]\n jmp 802b\n 803:\n"
        )
    };
}
pub(crate) use check;

#[derive(Debug)]
struct Entered {
    start: u32,
    len: u32,
    key: Key,
    points: Vec<Point>,
}

#[derive(Debug, Default)]
pub struct Table(Mutex<Vec<Entered>>);

impl Blocks for Table {
    fn point(&self, host: u32) -> Option<(Key, Point)> {
        let blocks = self.0.lock().expect("the blocks");
        let b = blocks.iter().find(|b| (b.start..b.start + b.len).contains(&host))?;
        let point = b.points.iter().rfind(|p| p.host <= host - b.start)?;
        Some((b.key, *point))
    }

    fn block(&self, host: u32) -> Option<BlockId> {
        let blocks = self.0.lock().expect("the blocks");
        blocks.iter().position(|b| (b.start..b.start + b.len).contains(&host)).map(|i| BlockId(i as u32))
    }
}

pub struct Rig {
    pub area: Area,
    pub code: Arc<CodeMemory>,
    pub ram: Arc<GuestRam>,
    pub memory: Arc<Memory>,
    pub blocks: Arc<Table>,
    next: u32,
    written: Vec<u8>,
}

/// A point at `host` for the guest instruction at `guest`.
pub fn point(host: u32, guest: u16, flags: FlagsAt) -> Point {
    Point { host, guest, flags }
}

impl Rig {
    pub fn new() -> Rig {
        Rig::with(CodeMemory::new(1 << 20).expect("code memory"))
    }

    /// As on a CPU where XRSTOR can't put the x87 registers in their initial state.
    pub fn without_xrstor() -> Rig {
        Rig { area: Area::new_without_xrstor(&Model::ANDROID).expect("an area"), ..Rig::new() }
    }

    pub fn with(code: CodeMemory) -> Rig {
        let ram = Arc::new(GuestRam::new(0, 16 << 20).expect("RAM"));
        // Each page starts with its own number, so that a load says which one it reached.
        for page in 0..(16u64 << 20) / 4096 {
            for word in 0..512 {
                ram.write(page * 4096 + word * 8, &((page << 16) | word).to_le_bytes()).expect("in RAM");
            }
        }
        Rig {
            area: Area::new(&Model::ANDROID).expect("an area"),
            code: Arc::new(code),
            memory: Arc::new(Memory::new(ram.clone())),
            ram,
            blocks: Arc::default(),
            next: 0,
            written: Vec::new(),
        }
    }

    pub fn block(&mut self, key: Key, code: &[u8], points: Vec<Point>) -> Block {
        let entry = self.next;
        self.next += (code.len() as u32).next_multiple_of(16);
        self.code.write(entry, code);
        self.written.resize(entry as usize, 0xcc);
        self.written.extend(code);
        let mut blocks = self.blocks.0.lock().expect("the blocks");
        blocks.push(Entered { start: entry, len: code.len() as u32, key, points });
        Block { id: BlockId(blocks.len() as u32 - 1), entry }
    }

    /// How much code there is.
    pub fn code_len(&self) -> u32 {
        self.next
    }

    /// 16 bytes of it.
    pub fn code_at(&self, at: u32) -> Vec<u8> {
        self.code_at_len(at, 16)
    }

    pub fn code_at_len(&self, at: u32, len: usize) -> Vec<u8> {
        let mut bytes = self.written[at as usize..].to_vec();
        bytes.resize(len, 0xcc);
        bytes
    }

    /// A block at [`PC`] with one point, whose flags are the host's.
    pub fn simple(&mut self, mode: CodeMode, code: &[u8]) -> Block {
        self.block(key(PC, mode), code, vec![point(0, 0, FlagsAt::Host)])
    }

    pub fn run(&mut self, at: Block) -> Left {
        self.area.run(&self.code, &self.memory, &*self.blocks, at)
    }

    pub fn resume(&mut self) -> Option<Left> {
        self.area.resume(&self.code, &self.memory, &*self.blocks)
    }

    /// Caches the 4 KiB page `va` is in, as physical page number `frame`.
    pub fn insert(&mut self, va: u64, frame: u64, pcid: u16, kind: Kind) {
        let (entry, physical) = kind.entry(va, frame, pcid);
        let host = self.memory.page(physical).expect("RAM");
        self.area.insert(va, entry, host, kind.writable);
    }
}

pub fn key(pc: u64, mode: CodeMode) -> Key {
    Key { pc, frame: pc & 0xff_f000, mode }
}

/// What a page is, for [`Rig::insert`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kind {
    pub user: bool,
    pub writable: bool,
    pub global: bool,
    pub size: Size,
}

pub const USER_PAGE: Kind = Kind { user: true, writable: true, global: false, size: Size::Small };
pub const KERNEL_PAGE: Kind = Kind { user: false, writable: true, global: true, size: Size::Small };

impl Kind {
    /// The entry a walk would give, and the physical address of `va`'s 4 KiB. A larger page is given a frame such that
    /// `va`'s piece is `frame`.
    pub fn entry(self, va: u64, frame: u64, pcid: u16) -> (Entry, u64) {
        let physical = frame << 12;
        let base = physical & !emu_x86walk::offset_mask(self.size);
        assert_eq!((physical ^ va) & emu_x86walk::offset_mask(self.size) & !0xfff, 0, "not the piece at that address");
        let page = Page {
            frame: base,
            size: self.size,
            writable: self.writable,
            user: self.user,
            no_execute: false,
            global: self.global,
            dirty: self.writable,
        };
        (entry(va, pcid, page), physical)
    }
}

/// Stores 8 bytes at the physical address `at`.
pub fn put(ram: &GuestRam, at: u64, value: u64) {
    ram.write(at, &value.to_le_bytes()).expect("in RAM");
}

/// The first word of physical page `frame`.
pub fn first_word(frame: u64) -> u64 {
    frame << 16
}

/// A block that loads 8 bytes from [rcx] into rax and asks for the interpreter. The guest's load is at 0, the rest at 3.
pub fn load(rig: &mut Rig, mode: CodeMode) -> Block {
    let code: &[u8] = if mode.cpl() < 3 && mode.has(CodeMode::USER_PAGES) {
        let word = area::access(mode, 8, false, false);
        let mut code = code!(check!("TABLE", "0", "4088", "WORD", "mov rax, [r10 + r11]"), mark!(1), "call qword ptr gs:[{INTERPRET}]";
            TABLE = area::BOTH_TLB, WORD = 0x7777_7777, MISS = area::stub::MISS, INTERPRET = area::stub::INTERPRET)
        .to_vec();
        put_word(&mut code, word);
        code.leak()
    } else if mode.cpl() == 3 {
        let word = area::access(mode, 8, false, false);
        let mut code = code!(check!("TABLE", "0", "4088", "WORD", "mov rax, [r10 + r11]"), mark!(1), "call qword ptr gs:[{INTERPRET}]";
            TABLE = area::USER_TLB, WORD = 0x7777_7777, MISS = area::stub::MISS, INTERPRET = area::stub::INTERPRET)
        .to_vec();
        put_word(&mut code, word);
        code.leak()
    } else {
        let word = area::access(mode, 8, false, false);
        let mut code = code!(check!("TABLE", "0", "4088", "WORD", "mov rax, [r10 + r11]"), mark!(1), "call qword ptr gs:[{INTERPRET}]";
            TABLE = area::KERNEL_TLB, WORD = 0x7777_7777, MISS = area::stub::MISS, INTERPRET = area::stub::INTERPRET)
        .to_vec();
        put_word(&mut code, word);
        code.leak()
    };
    let end = at_mark(code, 1);
    rig.block(key(PC, mode), code, vec![point(0, 0, FlagsAt::Saved), point(end, 3, FlagsAt::Host)])
}

/// The same for a store of rax.
pub fn store(rig: &mut Rig, mode: CodeMode) -> Block {
    assert_eq!(mode.cpl(), 3);
    let mut code = code!(check!("TABLE", "8", "4088", "WORD", "mov [r10 + r11], rax"), mark!(1), "call qword ptr gs:[{INTERPRET}]";
        TABLE = area::USER_TLB, WORD = 0x7777_7777, MISS = area::stub::MISS, INTERPRET = area::stub::INTERPRET)
    .to_vec();
    put_word(&mut code, area::access(mode, 8, true, false));
    let end = at_mark(&code, 1);
    rig.block(key(PC, mode), &code, vec![point(0, 0, FlagsAt::Saved), point(end, 3, FlagsAt::Host)])
}

/// Puts `word` where a block has 0x77777777.
pub fn put_word(code: &mut [u8], word: u32) {
    let at = code.windows(4).position(|w| w == [0x77; 4]).expect("a place for the word");
    code[at..at + 4].copy_from_slice(&word.to_le_bytes());
}

/// Puts `word` where a block has 0x8877665544332211.
pub fn put_long(code: &mut [u8], word: u64) {
    let at = code.windows(8).position(|w| w == 0x8877_6655_4433_2211u64.to_le_bytes()).expect("a place for the word");
    code[at..at + 8].copy_from_slice(&word.to_le_bytes());
}

/// The CPU's name, for the numbers.
pub fn cpu_name() -> String {
    let info = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    info.lines().find_map(|l| l.strip_prefix("model name")).map_or("unknown".into(), |l| l.trim_start_matches(['\t', ' ', ':']).into())
}

/// Where a [`Guest`]'s code begins, whose physical address is the same, and its data, in linear and in physical memory.
pub const CODE: u64 = 0x40_0000;
pub const DATA: u64 = 0x1000_0000;
const DATA_FRAME: u64 = 0x100_0000;
/// How much data it has.
pub const DATA_LEN: u64 = 80 << 20;

/// Guest code from [`CODE`] on, put together piece by piece.
#[derive(Clone, Debug, Default)]
pub struct Image {
    pub bytes: Vec<u8>,
    /// The address of the `hlt` that ends it.
    pub stop: u64,
}

impl Image {
    /// Puts code at `at`. The address behind it.
    pub fn put(&mut self, at: u64, code: &[u8]) -> u64 {
        let from = (at - CODE) as usize;
        let to = from + code.len();
        if self.bytes.len() < to {
            self.bytes.resize(to, 0xcc);
        }
        self.bytes[from..to].copy_from_slice(code);
        at + code.len() as u64
    }

    /// The same for an instruction that ends in the 32-bit distance to `to`: `opcode` is what comes before that.
    pub fn near(&mut self, at: u64, opcode: &[u8], to: u64) -> u64 {
        let end = at + opcode.len() as u64 + 4;
        let distance = to.wrapping_sub(end) as u32;
        self.put(at, &[opcode, &distance.to_le_bytes()].concat())
    }

    /// Ends a loop: `dec rbx; jne top; hlt`.
    pub fn again(&mut self, at: u64, top: u64) -> u64 {
        let at = self.put(at, &[0x48, 0xff, 0xcb]);
        self.stop = self.near(at, &[0x0f, 0x85], top);
        self.put(self.stop, &[0xf4])
    }
}

/// A vCPU at CPL 3 whose blocks the generator makes and the cache links, as `emu-x86soft`'s loop has them do it. Every page of its
/// data is there, but no guest page tables: a walk costs nothing here.
pub struct Guest {
    pub area: Area,
    pub ram: Arc<GuestRam>,
    code: CodeMemory,
    memory: Memory,
    cache: Cache,
    grace: Grace,
    pub image: Image,
}

/// The cache's way to the code and the one vCPU.
struct Host<'a>(&'a CodeMemory, Remote);

impl emu_x86cache::Host for Host<'_> {
    fn write(&self, at: u32, code: &[u8]) {
        self.0.write(at, code);
    }
    fn patch(&self, patch: Patch) {
        self.0.patch(patch);
    }
    fn serialize(&self) {
        self.0.serialize();
    }
    fn forget(&self, _: usize) {
        self.1.forget();
    }
    fn clear_write_tags(&self, _: usize, frame: u64) {
        self.1.clear_write_tags(frame);
    }
    fn poke(&self, _: usize) {
        unreachable!("the only vCPU waits for nobody")
    }
}

/// What a run of a [`Guest`] finds its blocks and pages in.
struct Found<'a>(&'a Cache, &'a Inside<'a>, &'a Memory);

impl Blocks for Found<'_> {
    fn point(&self, host: u32) -> Option<(Key, Point)> {
        self.0.point(self.1, host)
    }
    fn block(&self, host: u32) -> Option<BlockId> {
        self.0.block_at(self.1, host)
    }
    fn fill(&self, area: &mut Area, _: u32, va: u64, _: Access) -> bool {
        let Some(offset) = va.checked_sub(DATA).filter(|o| *o < DATA_LEN) else { return false };
        let (entry, physical) = USER_PAGE.entry(va, (DATA_FRAME + offset) >> 12, 0);
        area.insert(va, entry, self.2.page(physical).expect("RAM"), true);
        true
    }
}

impl Guest {
    /// It starts at [`CODE`], with 1.0 in every SSE register and in four of x87's, and all exceptions masked.
    pub fn new(image: &Image) -> Guest {
        let len = DATA_FRAME + DATA_LEN;
        let ram = Arc::new(GuestRam::new(0, len).expect("RAM"));
        let mut area = Area::new(&Model::ANDROID).expect("an area");
        let s = area.state();
        s.rip = CODE;
        s.rflags = 2;
        s.fpu.0.fill(0);
        s.fpu.0[..2].copy_from_slice(&0x37fu16.to_le_bytes());
        s.fpu.0[4] = 0x0f;
        s.fpu.0[24..28].copy_from_slice(&0x1f80u32.to_le_bytes());
        s.fpu.0[32..160].as_chunks_mut::<16>().0.iter_mut().for_each(|r| r[7..10].copy_from_slice(&[0x80, 0xff, 0x3f]));
        s.fpu.0[160..416].as_chunks_mut::<4>().0.iter_mut().for_each(|r| *r = 1f32.to_le_bytes());
        Guest {
            area,
            code: CodeMemory::new(16 << 20).expect("code memory"),
            memory: Memory::new(ram.clone()),
            ram,
            cache: Cache::new(16 << 20, (len >> 12) as usize, 1).expect("a cache"),
            grace: Grace::new(1),
            image: image.clone(),
        }
    }

    /// Stores 8 bytes of data at the linear address `at`.
    pub fn put(&self, at: u64, value: u64) {
        put(&self.ram, at - DATA + DATA_FRAME, value);
    }

    /// Gives the data's memory back to the host, which has to find some again at the next access.
    pub fn discard(&self) {
        self.ram.discard(DATA_FRAME, DATA_LEN).expect("in RAM");
    }

    /// Translates the block at `key`. False when the instruction there is the interpreter's.
    fn make(&self, key: &Key) -> bool {
        let host = Host(&self.code, self.area.remote());
        let source = self.cache.watch(key.frame, !0).clear(&self.cache, &self.grace, Some(0), &host).wait(&self.cache, &host);
        let bytes = &self.image.bytes[(key.pc - CODE) as usize..];
        let bytes = &bytes[..bytes.len().min(4096 - (key.pc & 4095) as usize)];
        let (cpu, page, mut unit) = (HostCpu { tsc: true, ..HostCpu::default() }, self.cache.page(key), Unit::default());
        let made = generate(cpu, &Model::ANDROID, key, page.map(|id| id.0), bytes, &mut unit).is_ok();
        if made {
            self.cache.publish(&source, key, page, &unit, &host).expect("room for it");
        }
        made
    }

    /// Runs from RIP on, until something comes up that isn't about finding blocks or pages. RIP is then where to go on.
    pub fn run(&mut self) -> Left {
        let mut from = None;
        let mut inside = self.grace.enter(0).expect("nobody stops it");
        loop {
            let pc = self.area.registers().rip;
            let key = Key { pc, frame: pc & !4095, mode: CodeMode(USER.0 | CodeMode::SSE) };
            let Some(block) = self.cache.find(&inside, &key) else {
                // A block is made outside, as the wait for others asks.
                drop(inside);
                if !self.make(&key) {
                    return Left::Interpret;
                }
                inside = self.grace.enter(0).expect("nobody stops it");
                continue;
            };
            if let Some(number) = self.cache.page(&key) {
                self.area.set_page(&key, USER_PAGE.entry(pc, pc >> 12, 0).0, number);
                self.area.set_jump(&key, block);
            }
            if let Some((id, exit)) = from.take() {
                self.cache.link(id, exit, block.id, &Host(&self.code, self.area.remote()));
            }
            match self.area.run(&self.code, &self.memory, &Found(&self.cache, &inside, &self.memory), block) {
                Left::NoBlock { from: exit } => from = exit,
                left => return left,
            }
        }
    }
}
