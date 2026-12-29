//! A vCPU, guest RAM and blocks written by hand, for the tests of the runtime.
#![allow(dead_code, unused_macros, unused_imports)]

use std::sync::{Arc, Mutex};

use emu_hvf::GuestRam;
use emu_x86cache::{Block, BlockId, NewCode};
use emu_x86cpu::CodeMode;
use emu_x86dec::Model;
use emu_x86gen::{FlagsAt, Key, Point, area};
use emu_x86walk::tlb::{Entry, entry};
use emu_x86walk::{Page, Size};
use simee_emu_x86run::{Area, Blocks, CodeMemory, Left, Memory};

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
        let mut blocks = self.blocks.0.lock().expect("the blocks");
        let id = BlockId(blocks.len() as u32);
        let of = self.code.id();
        self.code.write_block(NewCode { of, id, at: entry, code });
        self.written.resize(entry as usize, 0xcc);
        self.written.extend(code);
        blocks.push(Entered { start: entry, len: code.len() as u32, key, points });
        Block { of, id, entry }
    }

    /// The same place in another code memory.
    pub fn in_other(code: &CodeMemory, block: Block) -> Block {
        Block { of: code.id(), ..block }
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
