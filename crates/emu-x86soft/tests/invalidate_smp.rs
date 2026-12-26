//! Mappings and code that change at random while 2 to 4 vCPUs run it, against all that leads from block to block: links, the jump
//! cache, predicted returns and evictions. `invalidate.rs` has the same for one vCPU, where every answer is known beforehand.
//!
//! Every vCPU goes from function to function, as the kernel or the user, through pages of a few processes, each with PCIDs of its own
//! numbering, and changes the process when its own script says so. Each function writes a number into its vCPU's log that no other
//! function ever has. Whoever gets a lock makes the next change of one common script, as a kernel does:
//!
//! - entries of page tables, or a page directory's: then an interrupt for everyone, who drop what they may have by INVLPG, INVPCID or
//!   a load of CR3, now or when that process comes next, and answer; only then is a frame that nobody has any more used again;
//! - code that is in use: an interrupt gathers everyone, the code is written, and each executes CPUID before it goes on
//!   (SDM 3A, "Handling Self- and Cross-Modifying Code").
//!
//! After each walk a vCPU also writes a number into its own next instruction, in a page that only it runs, and adds to a word beside the
//! next vCPU's code of that kind: what it runs then is new at once ("Self-Modifying Code", in the same place), whoever took the block away.
//!
//! How the vCPUs' instructions fall between each other is different every time, and no answer depends on it. The next change starts
//! when all have answered the last, and a vCPU's answers have their places in its log. So what it ran after its answer to change n is
//! as n left it, or as n + 1 does if that is under way: until the answer both are right, for each access by itself. The test goes
//! along each log and takes a function for wrong only if it is neither, or isn't where the one before went.
//!
//! `SIMEE_X86_INVALIDATE_SEEDS` is how many seeds to run, `SIMEE_X86_INVALIDATE_SEED` the first. Each is named when it begins, for one
//! that takes the whole process down. It ends after two that were wrong.

mod rig;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write as _;
use std::rc::Rc;
use std::time::Duration;

use emu_x86cpu::cr4;
use iced_x86::code_asm::*;
use rig::*;
use simee_emu_x86soft::{End, Engine};

type Asm = Result<(), IcedError>;

const SEEDS: u64 = 8;
/// In a [`full`] run.
const MANY_SEEDS: u64 = 1000;
/// So many wrong ones are enough.
const MOST_WRONG: u64 = 2;
/// Changes in a seed's script.
const CHANGES: usize = 150;
/// How often a seed that failed is run again, to see how often it does.
const AGAIN: usize = 20;
/// The same for one that hung, which takes [`Guest::patience`] each time.
const AGAIN_LATE: usize = 2;

const PAGE: u64 = 4096;
const PAGES: usize = 16;
const SPACES: usize = 3;
/// 2 MiB of addresses each, of which the first pages are used. The first region is the same in every process, and global.
const REGIONS: usize = 3;
/// From here on, and nothing is mapped for 4 MiB before that: functions go a little past their region, and may go a region back.
const VA: u64 = 0x4040_0000;
/// The first region's entry in a page directory.
const FIRST: usize = 2;
const REGION: u64 = 2 << 20;
const FRAMES: u64 = 0x20_0000;
const FRAME_COUNT: usize = 32;
/// The page tables: three upper ones for each process, the shared region's, and two for each other region of a process.
const TABLES: u64 = 0x24_0000;
/// Each vCPU's page with the function that changes itself, and in there the word its neighbor adds to.
const SELVES: u64 = 0x27_0000;
const BESIDE: i32 = 0x3c;
/// What a vCPU has for itself, a page each.
const OWN: u64 = 0x28_0000;
const ORDERS: u64 = 0x2a_0000;
const ORDER_SIZE: u64 = 0x200;
const ANSWERED: u64 = 0x30_0000;
const STACKS: u64 = 0x34_0000;
const USER_STACKS: u64 = 0x35_0000;
const STACK_SIZE: u64 = 0x4000;
const WALKS: u64 = 0x38_0000;
const WALK_COUNT: usize = 1024;
const IMAGES: u64 = 0x40_0000;
const SCRIPT: u64 = 0x80_0000;
const LOGS: u64 = 0x100_0000;
const LOG_SIZE: u64 = 4 << 20;
const RAM_SIZE: u64 = 32 << 20;

// In a vCPU's own page.
const SPACE: i32 = 0;
/// A byte for each process: its entries have to go before it runs again.
const LATER: i32 = 8;
/// Where its next answer goes.
const ANSWER: i32 = 0x10;
/// CR3 for each process.
const ROOTS: i32 = 0x20;
/// How many walks it made.
const MADE: i32 = 0x40;
const LEFT: i32 = 0x44;
const SAVED: i32 = 0x48;
const LIMIT: i32 = 0x50;
const FULL: i32 = 0x58;
const DESCRIPTOR: i32 = 0x60;
const BUSY: i32 = 0x70;
/// The function that changes itself, and the word beside the neighbor's.
const ITSELF: i32 = 0x78;
const NEIGHBOR: i32 = 0x80;
const USER_STACK: i32 = 0x88;
/// A task state segment, for the stack of interrupts from user mode, a descriptor table with it, and what loads that.
const TASK: i32 = 0x200;
const DESCRIPTORS: i32 = 0x300;
const POINTER: i32 = 0x380;
/// The task's selector.
const SELECTOR: u16 = 0x30;

const READY: u64 = word(0);
const LOCK: u64 = word(1);
/// The next change's operations.
const NEXT: u64 = word(2);
/// The order that the interrupt is about.
const ORDER: u64 = word(3);
const ANSWERS: u64 = word(4);
const GATHERED: u64 = word(5);
/// The number of the last change whose code is written.
const GO: u64 = word(6);
const QUIT: u64 = word(7);
/// Set by an exception that nothing here may raise.
const ASTRAY: u64 = word(8);

const VECTOR: u8 = 0x52;
/// The end of a walk in user mode.
const LEAVE: u8 = 0x53;

// A log's entries have 8 bytes. A function's have its number and 0, and the others one of these in the upper half.
const END: u64 = 1;
/// The error code, plus [`IS_FAULT`]. The next entry is the address.
const FAULT: u64 = 2;
const IS_FAULT: u64 = 0x100;
/// The vector. The next entry is RIP.
const BAD: u64 = 3;
/// The number that an instruction had which was written just before. It has to be the walk's.
const OWN_CODE: u64 = 4;

// How a vCPU drops entries.
const BY_INVLPG: usize = 0;
const BY_ADDRESS: usize = 1;
const BY_PCID: usize = 2;
const BY_CR3: usize = 3;
const BY_EVERYTHING: usize = 4;
const BY_PGE: usize = 5;
const WAYS: [&str; 6] = ["invlpg", "invpcid 0", "invpcid 1", "cr3", "invpcid 2", "cr4.pge"];
const EVERY_SPACE: u32 = u32::MAX;

const PRESENT: u64 = 1;
const WRITABLE: u64 = 2;
const USER: u64 = 4;
const ACCESSED: u64 = 0x20;
const DIRTY: u64 = 0x40;
const GLOBAL: u64 = 0x100;

/// Numbers from a seed: SplitMix64, by Sebastiano Vigna, in the public domain.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let z = (self.0 ^ self.0 >> 30).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        let z = (z ^ z >> 27).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ z >> 31
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() >> 32) as usize % n
    }
    fn percent(&mut self, p: usize) -> bool {
        self.below(100) < p
    }
    fn of<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len())]
    }
}

// ---- functions

/// How a function ends. All begin alike: the number goes into the log, and when the walk's fuel is used up they return.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// The rest of the page before's [`Kind::Cross`], at the start of every page.
    Head,
    Jump,
    /// By the fuel's lowest bit.
    Branch,
    /// This and the next three go on to the function behind them, at once or on return.
    Call,
    CallRegister,
    CallMemory,
    Fall,
    JumpRegister,
    JumpMemory,
    /// A return to where no call came from.
    PushReturn,
    Return,
    /// Adds to a number beside its code, so that blocks go though no code changes, at any time and on any vCPU.
    Count,
    /// The last 4 bytes of a page: the instruction that writes the number has half of that in the next page.
    Cross,
}

impl Kind {
    fn goes_on(self) -> bool {
        matches!(self, Kind::Call | Kind::CallRegister | Kind::CallMemory | Kind::Fall)
    }
}

/// What changes in a function: its number, two places from its page's start on, and an address.
#[derive(Clone, Copy, Debug, Default)]
struct Function {
    number: u32,
    near: [i32; 2],
    far: u64,
}

/// Where a page's functions are, the same in every page.
#[derive(Clone, Debug)]
struct Layout {
    kinds: Vec<Kind>,
    starts: Vec<usize>,
    /// The function that starts at each byte.
    at: Vec<Option<u8>>,
}

fn encode(kind: Kind, start: usize, f: &Function) -> Vec<u8> {
    let number = f.number.to_le_bytes();
    let mut b = match kind {
        Kind::Cross => return vec![0xc7, 0x07, number[0], number[1]],
        // The upper half of the number.
        Kind::Head => number[..2].to_vec(),
        // mov dword ptr [rdi], number
        _ => [&[0xc7, 0x07], &number[..]].concat(),
    };
    // lea rdi, [rdi + 8]; dec ebp; jns over the return; ret
    b.extend([0x48, 0x8d, 0x7f, 0x08, 0xff, 0xcd, 0x79, 0x01, 0xc3]);
    let near = |b: &mut Vec<u8>, opcode: &[u8], to: i32| {
        b.extend(opcode);
        let end = (start + b.len() + 4) as i32;
        b.extend((to - end).to_le_bytes());
    };
    let far = f.far.to_le_bytes();
    match kind {
        Kind::Jump | Kind::Head => near(&mut b, &[0xe9], f.near[0]),
        Kind::Branch => {
            // test bpl, 1; jnz; jmp
            near(&mut b, &[0x40, 0xf6, 0xc5, 0x01, 0x0f, 0x85], f.near[0]);
            near(&mut b, &[0xe9], f.near[1]);
        }
        Kind::Call => near(&mut b, &[0xe8], f.near[0]),
        // mov rax, far, and then jmp rax, call rax, or push rax and ret
        Kind::JumpRegister | Kind::CallRegister | Kind::PushReturn => {
            b.extend([0x48, 0xb8]);
            b.extend(far);
            b.extend(match kind {
                Kind::JumpRegister => [0xff, 0xe0],
                Kind::CallRegister => [0xff, 0xd0],
                _ => [0x50, 0xc3],
            });
        }
        Kind::JumpMemory => {
            b.extend([0xff, 0x25, 0, 0, 0, 0]);
            b.extend(far);
        }
        Kind::CallMemory => {
            // It returns to a jump over the address.
            b.extend([0xff, 0x15, 2, 0, 0, 0, 0xeb, 0x08]);
            b.extend(far);
        }
        Kind::Count => {
            // inc dword ptr [rip + 5], which is behind the jump
            b.extend([0xff, 0x05, 5, 0, 0, 0]);
            near(&mut b, &[0xe9], f.near[0]);
            b.extend([0; 4]);
        }
        Kind::Return => b.push(0xc3),
        Kind::Fall | Kind::Cross => {}
    }
    b
}

impl Layout {
    fn new(r: &mut Random) -> Layout {
        use Kind::*;
        let mut kinds = vec![Jump, Jump, Branch, Branch, Call, Return, Count];
        for _ in 0..4 + r.below(8) {
            let any = [Jump, Branch, Call, CallRegister, CallMemory, Fall, JumpRegister, JumpMemory, PushReturn, Return, Count];
            kinds.push(r.of(&any));
        }
        for i in (1..kinds.len()).rev() {
            kinds.swap(i, r.below(i + 1));
        }
        // The last one has nobody behind it.
        kinds.push(Jump);
        kinds.insert(0, Head);
        let room = PAGE as usize - 4 - kinds.iter().map(|k| encode(*k, 0, &Function::default()).len()).sum::<usize>();
        let widest = r.of(&[1, 24, 2 * room / kinds.len() - 4]);
        let (mut starts, mut at, mut left) = (Vec::new(), 0, room);
        for kind in &kinds {
            starts.push(at);
            at += encode(*kind, 0, &Function::default()).len();
            if !kind.goes_on() {
                let gap = r.below(widest).min(left);
                (at, left) = (at + gap, left - gap);
            }
        }
        kinds.push(Cross);
        starts.push(PAGE as usize - 4);
        let mut by_start = vec![None; PAGE as usize];
        starts.iter().enumerate().for_each(|(i, start)| by_start[*start] = Some(i as u8));
        Layout { kinds, starts, at: by_start }
    }

    fn page(&self, functions: &[Function]) -> Vec<u8> {
        let mut page = vec![0xcc; PAGE as usize];
        for (i, f) in functions.iter().enumerate() {
            let code = encode(self.kinds[i], self.starts[i], f);
            page[self.starts[i]..][..code.len()].copy_from_slice(&code);
        }
        page
    }
}

// ---- the scripts

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Page {
    frame: usize,
    /// The user may run it. The kernel may run all.
    user: bool,
}

/// All that a vCPU may find, after a change. No frame is written while somebody has it, or everyone waits for that.
#[derive(Clone)]
struct State {
    map: Vec<Option<Page>>,
    frames: Vec<Rc<Vec<Function>>>,
}

fn place(space: usize, region: usize, page: usize) -> usize {
    PAGES * if region == 0 { 0 } else { 1 + (REGIONS - 1) * space + region - 1 } + page
}

/// The process, region and page.
fn parts(place: usize) -> (usize, usize, usize) {
    match place / PAGES {
        0 => (0, 0, place),
        n => ((n - 1) / (REGIONS - 1), (n - 1) % (REGIONS - 1) + 1, place % PAGES),
    }
}

fn address(region: usize, page: usize) -> u64 {
    VA + REGION * region as u64 + PAGE * page as u64
}

impl State {
    fn page(&self, walk: &Walk, va: u64) -> Option<Page> {
        let at = va.checked_sub(VA)?;
        let (region, page) = ((at / REGION) as usize, (at % REGION / PAGE) as usize);
        if region < REGIONS && page < PAGES { self.map[place(walk.space, region, page)] } else { None }
    }

    /// The frame that a walk runs there, if it may.
    fn frame(&self, walk: &Walk, va: u64) -> Option<usize> {
        self.page(walk, va).filter(|page| page.user || !walk.user).map(|page| page.frame)
    }

    /// Whether a page fault with that error code is right there: for want of a page, or of the right to it.
    fn faults(&self, walk: &Walk, va: u64, code: u64) -> bool {
        self.frame(walk, va).is_none() && self.page(walk, va).is_some() == (code & PRESENT != 0) && walk.user == (code & USER != 0)
    }
}

#[derive(Clone, Copy, Debug)]
struct Setup {
    cpus: usize,
    code_cache: u32,
    /// Of a hundred: walks that begin in another process than the last, and walks after which a vCPU tries to make a change.
    switches: usize,
    tries: usize,
    /// How often each of [`Change`].
    often: [usize; 5],
    /// Of a hundred times that entries are dropped, how often by the page.
    exact: usize,
    starts: usize,
    spaces: usize,
    /// Of a hundred: walks in user mode, and pages that the user may run.
    users: usize,
    pages: usize,
}

#[derive(Clone, Copy, Debug)]
enum Change {
    Move,
    Free,
    Rewrite,
    Swap,
    Flush,
}

const CHANGE: [Change; 5] = [Change::Move, Change::Free, Change::Rewrite, Change::Swap, Change::Flush];

/// Where a walk begins, and where it goes when that has returned.
#[derive(Clone, Copy, Debug)]
struct Walk {
    entry: u64,
    again: u64,
    fuel: u32,
    space: usize,
    user: bool,
    tries: bool,
}

/// What the vCPU that makes a change does for it.
#[derive(Clone, Copy)]
enum Op {
    /// The change is made.
    End,
    Store,
    Copy,
    Device,
    /// An order to drop entries: sends it, does the same, and waits for the answers.
    Drop,
    /// An order to come together, and the wait for that.
    Gather,
    /// Lets them go on, and waits for the answers.
    Go,
    Quit,
}

struct Made {
    setup: Setup,
    layout: Layout,
    walks: Vec<Vec<Walk>>,
    script: Vec<[u64; 4]>,
    orders: Vec<Vec<u8>>,
    images: Vec<Vec<u8>>,
    writes: Vec<Write>,
    /// After each change. The first is what it starts with.
    states: Vec<State>,
    /// The changes that everyone waited for.
    gathered: Vec<bool>,
    /// What each did, for whoever looks for a mistake.
    told: Vec<String>,
    /// The entries of the page tables, at the start and at the end.
    first: BTreeMap<u64, u64>,
    last: BTreeMap<u64, u64>,
}

fn upper(space: usize, level: usize) -> u64 {
    TABLES + PAGE * (3 * space + level) as u64
}

fn table(space: usize, region: usize, other: bool) -> u64 {
    TABLES + PAGE * (3 * SPACES + if region == 0 { 0 } else { 1 + 2 * ((REGIONS - 1) * space + region - 1) + usize::from(other) }) as u64
}

/// PCIDs are a CPU's own affair: each numbers the processes in its own way. 0 is one like the others.
fn cr3_of(cpu: usize, space: usize) -> u64 {
    upper(space, 0) | ((space + cpu) % SPACES) as u64
}

struct Maker {
    random: Random,
    made: Made,
    state: State,
    /// Which of its two tables a region has.
    other: [bool; SPACES * REGIONS],
    /// Frames that nobody has any more, since an earlier change.
    free: Vec<usize>,
    /// Frames that have been written since, before the change that is being made. Nobody has them yet.
    ready: Vec<usize>,
    numbers: u32,
    halves: u32,
}

fn make(seed: u64) -> Made {
    let mut random = Random(seed);
    let r = &mut random;
    let setup = Setup {
        cpus: 2 + r.below(3),
        code_cache: r.of(&[64 << 10, 128 << 10, 128 << 10, 256 << 10, 1 << 20, 8 << 20]),
        switches: r.of(&[2, 10, 30, 60]),
        tries: r.of(&[5, 20, 50, 100]),
        often: std::array::from_fn(|_| r.of(&[1, 5, 20, 50])),
        exact: r.of(&[20, 60, 90]),
        starts: r.of(&[2, 4, 12, 40]),
        spaces: 1 + r.below(SPACES),
        users: r.of(&[0, 50, 90, 100]),
        pages: r.of(&[70, 95, 100]),
    };
    let layout = Layout::new(r);
    let state = State { map: vec![None; place(SPACES - 1, REGIONS - 1, PAGES - 1) + 1], frames: Vec::new() };
    let made = Made {
        setup,
        layout,
        walks: Vec::new(),
        script: Vec::new(),
        orders: Vec::new(),
        images: Vec::new(),
        writes: Vec::new(),
        states: Vec::new(),
        gathered: vec![false],
        told: vec!["the start".into()],
        first: BTreeMap::new(),
        last: BTreeMap::new(),
    };
    let mut m = Maker {
        random,
        made,
        state,
        other: [false; SPACES * REGIONS],
        free: (FRAME_COUNT - 4..FRAME_COUNT).collect(),
        ready: Vec::new(),
        numbers: 0,
        halves: 0,
    };
    for _ in 0..FRAME_COUNT {
        let functions = m.functions();
        m.state.frames.push(Rc::new(functions));
    }
    for at in 0..m.state.map.len() {
        // Processes have most of their pages in common, as forked ones do.
        let first = (0, parts(at).1, parts(at).2);
        let same = parts(at).0 != 0 && m.random.percent(60);
        m.state.map[at] = if same {
            m.state.map[place(first.0, first.1, first.2)]
        } else if m.random.percent(95) {
            let frame = m.random.below(FRAME_COUNT - 4);
            Some(Page { frame, user: m.random.percent(setup.pages) })
        } else {
            None
        };
        let (space, region, page) = parts(at);
        let entry = m.entry(at, m.state.map[at]);
        m.made.last.insert(table(space, region, false) + 8 * page as u64, entry);
    }
    for space in 0..SPACES {
        for region in 0..REGIONS {
            m.made.last.insert(upper(space, 2) + 8 * (FIRST + region) as u64, table(space, region, false) | PRESENT | WRITABLE | USER);
        }
    }
    m.made.first = m.made.last.clone();
    m.made.states.push(m.state.clone());
    for number in 1..=CHANGES {
        m.change(number);
    }
    m.emit(Op::Quit, [0; 3]);
    m.walks();
    m.made
}

impl Maker {
    fn emit(&mut self, op: Op, words: [u64; 3]) {
        self.made.script.push([op as u64, words[0], words[1], words[2]]);
    }

    // ---- parts at random

    fn function(&mut self, i: usize) -> Function {
        let number = if matches!(self.made.layout.kinds[i], Kind::Head | Kind::Cross) {
            self.halves += 1;
            self.halves
        } else {
            self.numbers += 1;
            self.numbers
        };
        assert!(self.halves < 0x1_0000);
        let near = std::array::from_fn(|_| {
            let elsewhere = if self.random.percent(5) { self.random.of(&[REGION as i32, -(REGION as i32)]) } else { 0 };
            self.random.of(&[0, 0, 0, 1, 1, -1, -1, 2, -2]) * PAGE as i32 + self.start() as i32 + elsewhere
        });
        Function { number, near, far: self.address() }
    }

    fn functions(&mut self) -> Vec<Function> {
        (0..self.made.layout.kinds.len()).map(|i| self.function(i)).collect()
    }

    /// Where a function starts in its page: any but the one that is a page's start.
    fn start(&mut self) -> u64 {
        let i = 1 + self.random.below(self.made.layout.starts.len() - 1);
        self.made.layout.starts[i] as u64
    }

    fn address(&mut self) -> u64 {
        address(self.random.below(REGIONS), self.random.below(PAGES)) + self.start()
    }

    fn entry(&mut self, at: usize, page: Option<Page>) -> u64 {
        let Some(Page { frame, user }) = page else { return 0 };
        let global = if parts(at).1 == 0 { GLOBAL } else { 0 };
        let user = if user { USER } else { 0 };
        (FRAMES + PAGE * frame as u64) | PRESENT | WRITABLE | user | global | self.random.of(&[0, ACCESSED, ACCESSED | DIRTY])
    }

    fn page(&mut self) -> usize {
        let space = self.random.below(self.made.setup.spaces);
        place(space, self.random.below(REGIONS), self.random.below(PAGES))
    }

    /// A frame for a page: often one that was just written, or none at all.
    fn frame(&mut self) -> Option<usize> {
        if self.random.percent(6) {
            return None;
        }
        if !self.ready.is_empty() && self.random.percent(50) {
            return Some(self.random.of(&self.ready.clone()));
        }
        loop {
            // Not one that is to be written, or is being.
            if let Some(page) = self.state.map[self.random.below(self.state.map.len())] {
                return Some(page.frame);
            }
        }
    }

    // ---- what a change does

    fn store(&mut self, at: u64, entry: u64) {
        self.emit(Op::Store, [at, entry, 0]);
        self.made.last.insert(at, entry);
    }

    /// Writes a frame's bytes, from the first that differs to the last.
    fn write(&mut self, frame: usize, functions: Vec<Function>) {
        let (old, new) = (self.made.layout.page(&self.state.frames[frame]), self.made.layout.page(&functions));
        self.state.frames[frame] = Rc::new(functions);
        let differs = |i: &usize| old[*i] != new[*i];
        let first = (0..new.len()).find(differs).expect("its numbers are new");
        let last = (0..new.len()).rev().find(differs).expect("as above");
        let to = FRAMES + PAGE * frame as u64 + first as u64;
        if self.random.percent(30) {
            self.emit(Op::Device, [self.made.writes.len() as u64, 0, 0]);
            self.made.writes.push((to, new[first..=last].to_vec()));
        } else {
            self.emit(Op::Copy, [to, IMAGES + PAGE * self.made.images.len() as u64 + first as u64, (last - first + 1) as u64]);
            self.made.images.push(new);
        }
    }

    /// Another frame for a page.
    fn remap(&mut self, at: usize, frame: Option<usize>) {
        let (space, region, page) = parts(at);
        let new = frame.map(|frame| Page { frame, user: self.random.percent(self.made.setup.pages) });
        let entry = self.entry(at, new);
        self.store(table(space, region, self.other[space * REGIONS + region]) + 8 * page as u64, entry);
        self.state.map[at] = new;
    }

    /// Everyone drops these pages' entries. `upper`: also what they may have of a page directory.
    fn drop(&mut self, number: usize, pages: &[usize], upper: bool) {
        let ways: [usize; 4] = std::array::from_fn(|_| {
            if self.random.percent(self.made.setup.exact) {
                // Of upper tables' entries the manual says for INVPCID with an address only that they may go.
                if upper || self.random.percent(50) { BY_INVLPG } else { BY_ADDRESS }
            } else {
                self.random.of(&[BY_PCID, BY_CR3, BY_CR3, BY_EVERYTHING, BY_PGE])
            }
        });
        let mut order = [number as u32, 0].map(u32::to_le_bytes).concat();
        order.extend(ways.iter().flat_map(|w| (*w as u32).to_le_bytes()));
        order.extend((pages.len() as u64).to_le_bytes());
        for at in pages {
            let (space, region, page) = parts(*at);
            order.extend(address(region, page).to_le_bytes());
            order.extend(if region == 0 { EVERY_SPACE } else { space as u32 }.to_le_bytes());
            order.extend([0; 4]);
        }
        let _ = write!(self.made.told[number], "; dropped by {:?}", &ways.map(|w| WAYS[w])[..self.made.setup.cpus]);
        self.order(Op::Drop, order);
    }

    fn order(&mut self, op: Op, order: Vec<u8>) {
        assert!(order.len() <= ORDER_SIZE as usize);
        self.emit(op, [ORDERS + ORDER_SIZE * self.made.orders.len() as u64, 0, 0]);
        self.made.orders.push(order);
    }

    fn change(&mut self, number: usize) {
        self.made.told.push(String::new());
        self.made.gathered.push(false);
        let before = self.state.map.clone();
        // Frames that nobody has are written, by whoever is at it, while the others go on. They have to serialize before they run
        // that: they do on return from this change's interrupt, and the next change is the first to give it to anyone.
        let mut written = Vec::new();
        while !self.free.is_empty() && self.random.percent(60) {
            let frame = self.free.swap_remove(self.random.below(self.free.len()));
            let functions = self.functions();
            self.write(frame, functions);
            written.push(frame);
        }
        let mut told = if written.is_empty() { String::new() } else { format!("wrote the free frames {written:?}; ") };
        let mut n = self.random.below(self.made.setup.often.iter().sum());
        let which = self.made.setup.often.iter().position(|often| {
            let this = n < *often;
            n = n.saturating_sub(*often);
            this
        });
        match CHANGE[which.expect("less than all")] {
            Change::Move => {
                let mut pages: Vec<_> = (0..1 + self.random.below(5)).map(|_| self.page()).collect();
                pages.sort_unstable();
                pages.dedup();
                for at in &pages {
                    let frame = self.frame();
                    let old = self.state.map[*at];
                    self.remap(*at, frame);
                    let _ = write!(told, "{:?}: {old:?} to {:?}, ", parts(*at), self.state.map[*at]);
                }
                self.made.told[number] = told;
                self.drop(number, &pages, false);
            }
            // Nobody has a frame any more.
            Change::Free => {
                let frame = self.frame();
                let pages: Vec<_> = (0..before.len()).filter(|at| before[*at].is_some_and(|page| Some(page.frame) == frame)).collect();
                let few = pages.len() <= 12;
                let _ = write!(told, "frame {frame:?} leaves ");
                for at in pages.iter().filter(|_| few) {
                    let mut to = self.frame();
                    if to == frame {
                        to = None;
                    }
                    self.remap(*at, to);
                    let _ = write!(told, "{:?} for {:?}, ", parts(*at), self.state.map[*at]);
                }
                self.made.told[number] = told;
                self.drop(number, if few { &pages } else { &[] }, false);
            }
            // Code that is in use is written while all wait.
            Change::Rewrite => {
                self.made.gathered[number] = true;
                self.order(Op::Gather, [number as u32, 1].map(u32::to_le_bytes).concat());
                for _ in 0..1 + self.random.below(3) {
                    let Some(Page { frame, .. }) = before[self.random.below(before.len())] else { continue };
                    let mut functions = self.state.frames[frame].to_vec();
                    let one = self.random.below(functions.len());
                    let all = self.random.percent(30);
                    for i in if all { 0..functions.len() } else { one..one + 1 } {
                        functions[i] = self.function(i);
                    }
                    let _ = write!(
                        told,
                        "all wait while frame {frame}'s function {} is written, ",
                        if all { "all".into() } else { one.to_string() }
                    );
                    self.write(frame, functions);
                }
                self.made.told[number] = told;
                self.emit(Op::Go, [number as u64, 0, 0]);
            }
            // Another page table for a region.
            Change::Swap => {
                let (space, region) = (self.random.below(self.made.setup.spaces), 1 + self.random.below(REGIONS - 1));
                let _ = write!(told, "another page table for process {space}'s region {region}: ");
                let other = &mut self.other[space * REGIONS + region];
                *other = !*other;
                let new = table(space, region, *other);
                for page in 0..PAGES {
                    let at = place(space, region, page);
                    let frame = if self.random.percent(60) { before[at].map(|page| page.frame) } else { self.frame() };
                    self.remap(at, frame);
                }
                let _ = write!(told, "{:?}", &self.state.map[place(space, region, 0)..][..PAGES]);
                self.made.told[number] = told;
                let accessed = self.random.of(&[0, ACCESSED]);
                self.store(upper(space, 2) + 8 * (FIRST + region) as u64, new | PRESENT | WRITABLE | USER | accessed);
                let pages: Vec<_> = (0..PAGES).map(|page| place(space, region, page)).collect();
                self.drop(number, &pages, true);
            }
            Change::Flush => {
                self.made.told[number] = told;
                self.drop(number, &[], false);
            }
        }
        self.emit(Op::End, [0; 3]);
        let has = |map: &[Option<Page>], frame| map.iter().flatten().any(|page| page.frame == frame);
        let map = &self.state.map;
        self.free.extend((0..FRAME_COUNT).filter(|f| has(&before, *f) && !has(map, *f)));
        self.ready.retain(|f| !has(map, *f));
        self.ready.extend(written);
        self.made.states.push(self.state.clone());
    }

    fn walks(&mut self) {
        let setup = self.made.setup;
        let starts: Vec<_> = (0..setup.starts).map(|_| (self.address(), self.address(), 5 + self.random.below(60) as u32)).collect();
        for _ in 0..setup.cpus {
            let mut space = self.random.below(setup.spaces);
            let walks = (0..WALK_COUNT).map(|_| {
                if self.random.percent(setup.switches) {
                    space = self.random.below(setup.spaces);
                }
                let (entry, again, fuel) = self.random.of(&starts);
                Walk { entry, again, fuel, space, user: self.random.percent(setup.users), tries: self.random.percent(setup.tries) }
            });
            let walks = walks.collect();
            self.made.walks.push(walks);
        }
    }
}

// ---- the guest

/// The order's part that everyone does, and the answer. rdi is where the log goes on, rsi the APIC and r13 the vCPU's own page.
/// Changes rax, rbx, rcx, rdx and r8 to r11.
fn obey(a: &mut CodeAssembler, begin: &mut CodeLabel, answer: &mut CodeLabel) -> Asm {
    let [mut gather, mut everything, mut pge, mut item, mut lone, mut reload, mut later, mut by_address, mut by_pcid, mut wait, mut at] =
        std::array::from_fn(|_| a.create_label());
    a.set_label(begin)?;
    a.mov(r8, qword_ptr(ORDER))?;
    a.cmp(dword_ptr(r8 + 4), 0)?;
    a.jne(gather)?;
    a.mov(r9d, dword_ptr(r8 + r15 * 4 + 8))?;
    a.cmp(r9d, BY_EVERYTHING as i32)?;
    a.je(everything)?;
    a.cmp(r9d, BY_PGE as i32)?;
    a.je(pge)?;
    a.mov(r10, qword_ptr(r8 + 0x18))?;
    a.lea(r11, qword_ptr(r8 + 0x20))?;

    a.set_label(&mut item)?;
    a.test(r10, r10)?;
    a.jz(*answer)?;
    a.dec(r10)?;
    a.mov(rax, qword_ptr(r11))?;
    a.mov(ecx, dword_ptr(r11 + 8))?;
    a.add(r11, 16)?;
    // Global entries go by INVLPG, whatever the PCID.
    a.cmp(ecx, -1)?;
    a.je(lone)?;
    a.cmp(r9d, BY_ADDRESS as i32)?;
    a.je(by_address)?;
    a.cmp(r9d, BY_PCID as i32)?;
    a.je(by_pcid)?;
    a.cmp(ecx, dword_ptr(r13 + SPACE))?;
    a.jne(later)?;
    a.cmp(r9d, BY_CR3 as i32)?;
    a.je(reload)?;
    a.set_label(&mut lone)?;
    a.invlpg(byte_ptr(rax))?;
    a.jmp(item)?;
    a.set_label(&mut reload)?;
    a.mov(rcx, qword_ptr(r13 + rcx * 8 + ROOTS))?;
    a.mov(cr3, rcx)?;
    a.jmp(item)?;
    // Another process's: when it comes next.
    a.set_label(&mut later)?;
    a.mov(byte_ptr(r13 + rcx + LATER), 1)?;
    a.jmp(item)?;
    a.set_label(&mut by_address)?;
    a.xor(edx, edx)?;
    let mut invpcid = a.create_label();
    a.jmp(invpcid)?;
    a.set_label(&mut by_pcid)?;
    a.mov(edx, 1)?;
    a.set_label(&mut invpcid)?;
    a.mov(rcx, qword_ptr(r13 + rcx * 8 + ROOTS))?;
    a.and(ecx, 0xfff)?;
    a.mov(qword_ptr(r13 + DESCRIPTOR), rcx)?;
    a.mov(qword_ptr(r13 + DESCRIPTOR + 8), rax)?;
    a.invpcid(rdx, xmmword_ptr(r13 + DESCRIPTOR))?;
    a.jmp(item)?;

    a.set_label(&mut everything)?;
    a.mov(edx, 2)?;
    a.mov(qword_ptr(r13 + DESCRIPTOR), 0)?;
    a.mov(qword_ptr(r13 + DESCRIPTOR + 8), 0)?;
    a.invpcid(rdx, xmmword_ptr(r13 + DESCRIPTOR))?;
    a.jmp(*answer)?;
    a.set_label(&mut pge)?;
    a.mov(rax, cr4)?;
    for _ in 0..2 {
        a.xor(rax, cr4::PGE as i32)?;
        a.mov(cr4, rax)?;
    }
    a.jmp(*answer)?;

    a.set_label(&mut gather)?;
    a.lock().inc(dword_ptr(GATHERED))?;
    a.mov(ecx, dword_ptr(r8))?;
    a.set_label(&mut wait)?;
    a.pause()?;
    a.cmp(dword_ptr(GO), ecx)?;
    a.jne(wait)?;
    a.xor(eax, eax)?;
    a.cpuid()?;

    // The answer's place in the log is behind the last number that was written, whose function may not have counted it yet.
    a.set_label(answer)?;
    a.mov(r8, qword_ptr(ORDER))?;
    a.mov(r9d, dword_ptr(r8))?;
    a.mov(eax, edi)?;
    a.cmp(dword_ptr(rdi), 0)?;
    a.je(at)?;
    a.add(eax, 8)?;
    a.set_label(&mut at)?;
    a.mov(rcx, qword_ptr(r13 + ANSWER))?;
    a.mov(dword_ptr(rcx), r9d)?;
    a.mov(dword_ptr(rcx + 4), eax)?;
    a.add(rcx, 8)?;
    a.mov(qword_ptr(r13 + ANSWER), rcx)?;
    a.lock().inc(dword_ptr(ANSWERS))?;
    a.ret()
}

/// Makes the next change. Only one vCPU does at a time, so nobody interrupts it.
fn change(a: &mut CodeAssembler, cpus: usize, begin: &mut CodeLabel, obey: CodeLabel, answer: CodeLabel) -> Asm {
    let [mut next, mut end, mut store, mut copy, mut device, mut order, mut gather, mut go] = std::array::from_fn(|_| a.create_label());
    let send = |a: &mut CodeAssembler| {
        a.mov(rax, qword_ptr(rbx - 24))?;
        a.mov(qword_ptr(ORDER), rax)?;
        a.mov(dword_ptr(ANSWERS), 0)?;
        a.mov(dword_ptr(GATHERED), 0)?;
        icr(a, 0, 0xc_4000 | u32::from(VECTOR))
    };
    a.set_label(begin)?;
    a.mov(rbx, qword_ptr(NEXT))?;
    a.set_label(&mut next)?;
    a.mov(eax, dword_ptr(rbx))?;
    a.add(rbx, 32)?;
    for (op, to) in
        [(Op::Store, store), (Op::Copy, copy), (Op::Device, device), (Op::Drop, order), (Op::Gather, gather), (Op::Go, go), (Op::End, end)]
    {
        a.cmp(eax, op as i32)?;
        a.je(to)?;
    }
    // The end, for all who come here again too.
    a.mov(dword_ptr(QUIT), 1)?;
    a.ret()?;

    a.set_label(&mut store)?;
    a.mov(rcx, qword_ptr(rbx - 24))?;
    a.mov(rax, qword_ptr(rbx - 16))?;
    a.mov(qword_ptr(rcx), rax)?;
    a.jmp(next)?;

    a.set_label(&mut copy)?;
    a.mov(r10, rdi)?;
    a.mov(r11, rsi)?;
    a.mov(rdi, qword_ptr(rbx - 24))?;
    a.mov(rsi, qword_ptr(rbx - 16))?;
    a.mov(rcx, qword_ptr(rbx - 8))?;
    a.rep().movsb()?;
    a.mov(rdi, r10)?;
    a.mov(rsi, r11)?;
    a.jmp(next)?;

    a.set_label(&mut device)?;
    a.mov(eax, dword_ptr(rbx - 24))?;
    a.mov(dx, DEVICE)?;
    a.out(dx, eax)?;
    a.jmp(next)?;

    a.set_label(&mut order)?;
    send(a)?;
    a.push(rbx)?;
    a.call(obey)?;
    a.pop(rbx)?;
    wait_for(a, ANSWERS, cpus as i32)?;
    a.jmp(next)?;

    a.set_label(&mut gather)?;
    send(a)?;
    wait_for(a, GATHERED, cpus as i32 - 1)?;
    a.jmp(next)?;

    a.set_label(&mut go)?;
    a.mov(eax, dword_ptr(rbx - 24))?;
    a.mov(dword_ptr(GO), eax)?;
    a.call(answer)?;
    wait_for(a, ANSWERS, cpus as i32)?;
    a.jmp(next)?;

    // It serializes too, before it runs what it wrote.
    a.set_label(&mut end)?;
    a.mov(qword_ptr(NEXT), rbx)?;
    a.xor(eax, eax)?;
    a.cpuid()?;
    a.ret()
}

/// Stores ebx into the instruction after the store, whose number is what the log gets. It ends before [`BESIDE`], and begins a line.
fn change_itself() -> Vec<u8> {
    let code = assemble(64, 0, |a| {
        // Some time, for the neighbor.
        for _ in 0..4 {
            a.lock().inc(dword_ptr(r13 + BUSY))?;
        }
        // mov dword ptr [rip + 1], ebx; mov eax, 0
        a.db(&[0x89, 0x1d, 1, 0, 0, 0, 0xb8, 0, 0, 0, 0])?;
        a.mov(dword_ptr(rdi + 4), OWN_CODE as i32)?;
        a.mov(dword_ptr(rdi), eax)?;
        a.add(rdi, 8)?;
        a.ret()
    });
    assert!(code.len() <= BESIDE as usize, "{}", code.len());
    code
}

/// Exceptions. One ends the walk it happened in, or the guest when it isn't a page fault.
fn exceptions(a: &mut CodeAssembler, page_fault: &mut CodeLabel, bad: &mut [(u8, CodeLabel)], done: CodeLabel) -> Asm {
    let mut counted = a.create_label();
    a.set_label(page_fault)?;
    a.cmp(dword_ptr(rdi), 0)?;
    a.je(counted)?;
    a.add(rdi, 8)?;
    a.set_label(&mut counted)?;
    a.pop(rax)?;
    a.or(eax, IS_FAULT as i32)?;
    a.mov(dword_ptr(rdi + 4), FAULT as i32)?;
    a.mov(dword_ptr(rdi), eax)?;
    a.mov(rax, cr2)?;
    a.mov(qword_ptr(rdi + 8), rax)?;
    a.add(rdi, 16)?;
    a.mov(rsp, qword_ptr(r13 + SAVED))?;
    a.sti()?;
    a.jmp(done)?;
    for (vector, label) in bad {
        a.set_label(label)?;
        // RIP is behind the error code, where there is one.
        a.mov(rax, qword_ptr(rsp + if matches!(vector, 8 | 13) { 8 } else { 0 }))?;
        let mut counted = a.create_label();
        a.cmp(dword_ptr(rdi), 0)?;
        a.je(counted)?;
        a.add(rdi, 8)?;
        a.set_label(&mut counted)?;
        a.mov(dword_ptr(rdi + 4), BAD as i32)?;
        a.mov(dword_ptr(rdi), i32::from(*vector))?;
        a.mov(qword_ptr(rdi + 8), rax)?;
        a.mov(dword_ptr(ASTRAY), 1)?;
        exit(a)?;
    }
    Ok(())
}

fn code(a: &mut CodeAssembler, cpus: usize) -> Asm {
    let [mut over, mut interrupt, mut obeys, mut answer, mut changes, mut page_fault, mut done, mut leave] =
        std::array::from_fn(|_| a.create_label());
    let mut bad = [3, 6, 8, 13].map(|vector| (vector, a.create_label()));
    a.jmp(over)?;
    a.set_label(&mut interrupt)?;
    let all = [rax, rbx, rcx, rdx, r8, r9, r10, r11];
    for register in all {
        a.push(register)?;
    }
    a.call(obeys)?;
    eoi(a)?;
    for register in all.into_iter().rev() {
        a.pop(register)?;
    }
    a.iretq()?;
    a.set_label(&mut leave)?;
    a.mov(rsp, qword_ptr(r13 + SAVED))?;
    a.sti()?;
    a.jmp(done)?;
    obey(a, &mut obeys, &mut answer)?;
    change(a, cpus, &mut changes, obeys, answer)?;
    exceptions(a, &mut page_fault, &mut bad, done)?;

    a.set_label(&mut over)?;
    let mut other = a.create_label();
    a.test(r15, r15)?;
    a.jnz(other)?;
    gate(a, VECTOR, interrupt, 0)?;
    gate(a, LEAVE, leave, 3)?;
    gate(a, 14, page_fault, 0)?;
    for (vector, label) in bad {
        gate(a, vector, label, 0)?;
    }
    a.set_label(&mut other)?;
    a.mov(r13d, r15d)?;
    a.shl(r13d, 12)?;
    a.add(r13d, OWN as i32)?;
    a.mov(rsp, qword_ptr(r13 + TASK + 4))?;
    a.lgdt(tbyte_ptr(r13 + POINTER))?;
    a.mov(eax, i32::from(SELECTOR))?;
    a.ltr(ax)?;
    a.mov(edi, r15d)?;
    a.imul_3(edi, edi, LOG_SIZE as i32)?;
    a.add(edi, LOGS as i32)?;
    a.mov(r12d, r15d)?;
    a.shl(r12d, 15)?;
    a.add(r12d, WALKS as i32)?;
    a.mov(r14, r12)?;
    a.mov(rax, cr4)?;
    a.or(rax, cr4::PCIDE as i32)?;
    a.mov(cr4, rax)?;
    a.mov(rax, qword_ptr(r13 + ROOTS))?;
    a.mov(cr3, rax)?;
    meet(a, READY, cpus)?;
    a.sti()?;

    let [mut next, mut same, mut drop, mut load, mut not_last, mut quits, mut leaves, mut full, mut user, mut returned] =
        std::array::from_fn(|_| a.create_label());
    a.set_label(&mut next)?;
    a.cmp(rdi, qword_ptr(r13 + LIMIT))?;
    a.jae(full)?;
    // Another process? An order between these would be about the wrong one.
    a.mov(eax, dword_ptr(r12 + 20))?;
    a.cmp(eax, dword_ptr(r13 + SPACE))?;
    a.je(same)?;
    a.cli()?;
    a.mov(dword_ptr(r13 + SPACE), eax)?;
    a.mov(rcx, qword_ptr(r13 + rax * 8 + ROOTS))?;
    a.cmp(byte_ptr(r13 + rax + LATER), 0)?;
    a.jne(drop)?;
    a.bts(rcx, 63)?;
    a.jmp(load)?;
    a.set_label(&mut drop)?;
    a.mov(byte_ptr(r13 + rax + LATER), 0)?;
    a.set_label(&mut load)?;
    a.mov(cr3, rcx)?;
    a.sti()?;
    a.set_label(&mut same)?;
    a.mov(ebp, dword_ptr(r12 + 16))?;
    a.mov(qword_ptr(r13 + SAVED), rsp)?;
    a.cmp(dword_ptr(r12 + 28), 0)?;
    a.jne(user)?;
    a.lea(rax, qword_ptr(done))?;
    a.push(rax)?;
    a.push(qword_ptr(r12 + 8))?;
    a.jmp(qword_ptr(r12))?;

    a.set_label(&mut user)?;
    a.mov(rcx, qword_ptr(r13 + USER_STACK))?;
    a.lea(rax, qword_ptr(returned))?;
    a.mov(qword_ptr(rcx - 8), rax)?;
    a.mov(rax, qword_ptr(r12 + 8))?;
    a.sub(rcx, 16)?;
    a.mov(qword_ptr(rcx), rax)?;
    a.push(i32::from(UDATA))?;
    a.push(rcx)?;
    // RFLAGS, with interrupts on.
    a.push(0x202)?;
    a.push(i32::from(UCODE))?;
    a.push(qword_ptr(r12))?;
    a.iretq()?;
    a.set_label(&mut returned)?;
    a.int(i32::from(LEAVE))?;

    a.set_label(&mut done)?;
    a.mov(eax, dword_ptr(r13 + MADE))?;
    a.inc(eax)?;
    a.mov(dword_ptr(r13 + MADE), eax)?;
    a.mov(dword_ptr(rdi + 4), END as i32)?;
    a.mov(dword_ptr(rdi), eax)?;
    a.add(rdi, 8)?;
    a.mov(ebx, eax)?;
    a.call(qword_ptr(r13 + ITSELF))?;
    a.mov(rax, qword_ptr(r13 + NEIGHBOR))?;
    a.lock().inc(dword_ptr(rax))?;
    a.mov(ebx, dword_ptr(r12 + 24))?;
    a.add(r12, 32)?;
    a.lea(rax, qword_ptr(r14 + 32 * WALK_COUNT as i32))?;
    a.cmp(r12, rax)?;
    a.jb(not_last)?;
    a.mov(r12, r14)?;
    a.set_label(&mut not_last)?;
    a.cmp(dword_ptr(QUIT), 0)?;
    a.jne(quits)?;
    a.test(ebx, ebx)?;
    a.jz(next)?;
    a.lock().bts(dword_ptr(LOCK), 0)?;
    a.jc(next)?;
    a.call(changes)?;
    a.mov(dword_ptr(LOCK), 0)?;
    a.jmp(next)?;

    // The log is full: no more walks, but it still answers, and makes changes.
    a.set_label(&mut full)?;
    a.mov(dword_ptr(r13 + FULL), 1)?;
    a.pause()?;
    a.cmp(dword_ptr(QUIT), 0)?;
    a.jne(leaves)?;
    a.lock().bts(dword_ptr(LOCK), 0)?;
    a.jc(full)?;
    a.call(changes)?;
    a.mov(dword_ptr(LOCK), 0)?;
    a.jmp(full)?;

    // Some more walks after the last change.
    a.set_label(&mut quits)?;
    a.dec(dword_ptr(r13 + LEFT))?;
    a.jnz(next)?;
    a.set_label(&mut leaves)?;
    finish(a, cpus)
}

fn guest(mode: Mode, made: &Made) -> Guest {
    let setup = made.setup;
    let size = Size { cpus: setup.cpus, ram: RAM_SIZE, code_cache: setup.code_cache };
    let mut g = smp(mode, size, |a| code(a, setup.cpus));
    g.patience = Duration::from_secs(60);
    for space in 0..SPACES {
        g.word(upper(space, 0), upper(space, 1) | 7);
        g.word(upper(space, 1), LARGE | 7);
        g.word(upper(space, 1) + 8, upper(space, 2) | 7);
        g.word(upper(space, 1) + 0x18, DEVICES | 3);
    }
    made.first.iter().for_each(|(at, entry)| g.word(*at, *entry));
    for (frame, functions) in made.states[0].frames.iter().enumerate() {
        g.ram.write(FRAMES + PAGE * frame as u64, &made.layout.page(functions)).expect("in RAM");
    }
    for (i, order) in made.orders.iter().enumerate() {
        g.ram.write(ORDERS + ORDER_SIZE * i as u64, order).expect("in RAM");
    }
    for (i, image) in made.images.iter().enumerate() {
        g.ram.write(IMAGES + PAGE * i as u64, image).expect("in RAM");
    }
    let script: Vec<u8> = made.script.iter().flatten().flat_map(|w| w.to_le_bytes()).collect();
    assert!(ORDERS + ORDER_SIZE * made.orders.len() as u64 <= ANSWERED);
    assert!(IMAGES + PAGE * made.images.len() as u64 <= SCRIPT && SCRIPT + script.len() as u64 <= LOGS);
    g.ram.write(SCRIPT, &script).expect("in RAM");
    g.word(NEXT, SCRIPT);
    for (cpu, walks) in made.walks.iter().enumerate() {
        let own = OWN + PAGE * cpu as u64;
        // No process yet: the first walk loads its own.
        g.word(own + SPACE as u64, u32::MAX.into());
        g.word(own + ANSWER as u64, answers_at(cpu));
        (0..SPACES).for_each(|space| g.word(own + ROOTS as u64 + 8 * space as u64, cr3_of(cpu, space)));
        g.word((own + LEFT as u64) & !7, 40 << 32);
        g.ram.write(SELVES + PAGE * cpu as u64, &change_itself()).expect("in RAM");
        g.word(own + ITSELF as u64, SELVES + PAGE * cpu as u64);
        g.word(own + NEIGHBOR as u64, SELVES + PAGE * ((cpu + 1) % setup.cpus) as u64 + BESIDE as u64);
        g.word(own + USER_STACK as u64, USER_STACKS + STACK_SIZE * (cpu + 1) as u64);
        // RSP0. The rig's descriptors, but for the task's, which has 16 bytes.
        g.word(own + TASK as u64 + 4, STACKS + STACK_SIZE * (cpu + 1) as u64);
        (0..6).for_each(|n| g.word(own + DESCRIPTORS as u64 + 8 * n, g.peek(GDT + 8 * n)));
        g.word(own + DESCRIPTORS as u64 + u64::from(SELECTOR), 0x0000_8900_0000_0067 | (own + TASK as u64) << 16);
        g.ram.write(own + POINTER as u64, &0x3fu16.to_le_bytes()).expect("in RAM");
        g.word(own + POINTER as u64 + 2, own + DESCRIPTORS as u64);
        g.word(own + LIMIT as u64, log_at(cpu) + LOG_SIZE - 0x1_0000);
        for (i, w) in walks.iter().enumerate() {
            let words = [w.entry, w.again, u64::from(w.fuel) | (w.space as u64) << 32, u64::from(w.tries) | u64::from(w.user) << 32];
            words.iter().enumerate().for_each(|(n, word)| g.word(WALKS + 0x8000 * cpu as u64 + (32 * i + 8 * n) as u64, *word));
        }
    }
    assert!(g.ports.writes.set((g.ram.clone(), made.writes.clone())).is_ok());
    g
}

fn log_at(cpu: usize) -> u64 {
    LOGS + LOG_SIZE * cpu as u64
}

fn answers_at(cpu: usize) -> u64 {
    ANSWERED + 0x4000 * cpu as u64
}

// ---- what is right

/// One vCPU's log, and its answers: which change, and before which entry.
struct Log {
    entries: Vec<u64>,
    answers: Vec<(usize, usize)>,
}

impl Log {
    fn read(g: &Guest, cpu: usize) -> Log {
        let words = |at: u64, bytes: u64| {
            let mut all = vec![0; bytes as usize];
            g.ram.read(at, &mut all).expect("in RAM");
            all.as_chunks().0.iter().map(|w| u64::from_le_bytes(*w)).take_while(|w| *w != 0).collect::<Vec<_>>()
        };
        let answers = words(answers_at(cpu), 0x4000).into_iter();
        let answers = answers.map(|w| (w as u32 as usize, ((w >> 32).saturating_sub(log_at(cpu)) / 8) as usize)).collect();
        Log { entries: words(log_at(cpu), LOG_SIZE), answers }
    }

    /// What it did, for whoever looks for a mistake.
    fn tell(&self, made: &Made, entries: std::ops::Range<usize>, to: &mut String) {
        for i in entries.start..entries.end.min(self.entries.len()) {
            for (number, _) in self.answers.iter().filter(|(_, before)| *before == i) {
                let _ = writeln!(to, "      answers change {number}");
            }
            let exception = |i: usize| matches!(self.entries[i] >> 32, FAULT | BAD);
            if i > 0 && exception(i - 1) {
                let _ = writeln!(to, "    {i}: that was at {:x}", self.entries[i]);
            } else {
                let _ = writeln!(to, "    {i}: {}", made.meaning(self.entries[i]));
            }
        }
        if entries.end >= self.entries.len() {
            for (number, _) in self.answers.iter().filter(|(_, before)| *before >= self.entries.len()) {
                let _ = writeln!(to, "      answers change {number}");
            }
        }
    }
}

#[derive(Default)]
struct Sums {
    walks: u64,
    functions: u64,
    faults: u64,
    /// Functions that a change took away or brought, and that ran before the vCPU had answered it.
    between: u64,
    /// Answers in the middle of a walk.
    midway: u64,
}

/// Where a walk may be: the function's address, or [`OVER`], and all the ways it may return from there.
///
/// Those have their ends in common. Written out one by one they would double with each call while a page is at two addresses.
type Spot = (u64, Vec<Rc<Return>>);

struct Return {
    to: u64,
    then: Vec<Rc<Return>>,
}

const OVER: u64 = u64::MAX;

impl Made {
    /// The changes whose number a function has, and which one it is.
    fn meaning(&self, entry: u64) -> String {
        let (kind, low) = (entry >> 32, entry as u32);
        match kind {
            0 => {}
            END => return format!("the end of walk {low}"),
            OWN_CODE => return format!("ran {low} in the instruction it wrote"),
            FAULT => return format!("page fault, error code {:x}", u64::from(low) & !IS_FAULT),
            BAD => return format!("exception {low}"),
            _ => return format!("{entry:x}"),
        }
        let find = |number: u32, half: bool| {
            let mut found = Vec::new();
            for (n, state) in self.states.iter().enumerate() {
                for (frame, functions) in state.frames.iter().enumerate() {
                    let this = |(f, kind): (&Function, &Kind)| f.number == number && matches!(kind, Kind::Head | Kind::Cross) == half;
                    found.extend(functions.iter().zip(&self.layout.kinds).position(this).map(|i| (n, frame, i)));
                }
            }
            match (found.first(), found.last()) {
                (Some((first, frame, i)), Some((last, ..))) => {
                    format!("frame {frame}'s function {i} ({:?}), there from change {first} to {last}", self.layout.kinds[*i])
                }
                _ => "of no function".into(),
            }
        };
        if low >> 16 == 0 {
            format!("{low:x}: {}", find(low, false))
        } else {
            format!("{low:x}: {}; {}", find(low & 0xffff, true), find(low >> 16, true))
        }
    }

    /// Goes along a vCPU's log. An error has the entry that is wrong, how many changes the vCPU had answered, and what was right.
    fn check(&self, cpu: usize, log: &Log, sums: &mut Sums) -> Result<(), (usize, usize, String)> {
        let mut answered = 0;
        let mut answers = log.answers.iter().peekable();
        let mut walks = 0;
        // Where the last function was: the places it may have had, and the fuel after it. None between walks.
        let mut last: Option<(Vec<Spot>, i32)> = None;
        let mut faulted = false;
        let mut i = 0;
        while i < log.entries.len() {
            let entry = log.entries[i];
            let before = answered;
            while let Some((number, _)) = answers.next_if(|(_, at)| *at <= i) {
                if *number != answered + 1 {
                    return Err((i, answered, format!("the answer to change {number}")));
                }
                answered = *number;
            }
            // What is written while all wait is not there before the answer.
            let under_way = answered + 1 < self.states.len() && !self.gathered[answered + 1];
            let states = &self.states[before..=answered + usize::from(under_way)];
            let walk = self.walks[cpu][walks % WALK_COUNT];
            let (spots, fuel) = match &last {
                None => {
                    let over = Rc::new(Return { to: OVER, then: Vec::new() });
                    (vec![(walk.entry, vec![Rc::new(Return { to: walk.again, then: vec![over] })])], walk.fuel as i32)
                }
                Some((spots, fuel)) => (self.go_on(spots, *fuel, &walk, states), *fuel),
            };
            if last.is_some() {
                sums.midway += (answered - before) as u64;
            }
            let wrong = |i| Err((i, answered, self.expected(&spots, &walk, &states[states.len().saturating_sub(2)..])));
            match entry >> 32 {
                0 => {
                    let now = &states[answered - before..];
                    let at: Vec<_> = spots.iter().filter_map(|spot| self.at(spot, entry as u32, &walk, now)).collect();
                    if faulted || at.is_empty() {
                        return wrong(i);
                    }
                    sums.functions += 1;
                    let one = |state: &State| at.iter().any(|spot| state.frame(&walk, spot.0) != now[0].frame(&walk, spot.0));
                    sums.between += u64::from(now.len() > 1 && one(&now[1]));
                    last = Some((at, fuel - 1));
                }
                END => {
                    if entry as u32 as usize != walks + 1 || !faulted && !spots.iter().any(|spot| spot.0 == OVER) {
                        return wrong(i);
                    }
                    walks += 1;
                    (last, faulted) = (None, false);
                }
                FAULT => {
                    let Some(at) = log.entries.get(i + 1) else { return wrong(i) };
                    let missing = |va: u64| at / PAGE == va / PAGE && states.iter().any(|s| s.faults(&walk, va, entry));
                    // At the next function, the second half of its first instruction, or the rest of the last one.
                    let next = spots.iter().any(|(va, _)| *va != OVER && (missing(*va) || va % PAGE == PAGE - 4 && missing(va + 4)));
                    let rest = last.iter().flat_map(|(spots, _)| spots).any(|(va, _)| missing(*va));
                    if faulted || !next && !rest {
                        return wrong(i);
                    }
                    faulted = true;
                    sums.faults += 1;
                    i += 1;
                }
                OWN_CODE if last.is_none() && log.entries[..i].last().is_some_and(|e| e >> 32 == END) => {
                    if entry as u32 as usize != walks {
                        return Err((i, answered, format!("{walks}, which was written just before")));
                    }
                }
                _ => return wrong(i),
            }
            i += 1;
        }
        sums.walks += walks as u64;
        Ok(())
    }

    /// The function at `spot`, if it can have written `number`. One that is in two pages goes on in the second.
    fn at(&self, spot: &Spot, number: u32, walk: &Walk, states: &[State]) -> Option<Spot> {
        let va = spot.0;
        if va == OVER {
            return None;
        }
        let i = usize::from(self.layout.at[(va % PAGE) as usize]?);
        let is = |va: u64, i: usize, number: u32| {
            states.iter().any(|s| s.frame(walk, va).is_some_and(|frame| s.frames[frame][i].number == number))
        };
        if self.layout.kinds[i] == Kind::Cross {
            return (is(va, i, number & 0xffff) && is(va + 4, 0, number >> 16)).then(|| (va + 4, spot.1.clone()));
        }
        is(va, i, number).then(|| spot.clone())
    }

    /// Where it may go from there. Every instruction may be the old or the new one.
    fn go_on(&self, spots: &[Spot], fuel: i32, walk: &Walk, states: &[State]) -> Vec<Spot> {
        let mut all: Vec<Spot> = Vec::new();
        let mut add = |to: u64, returns: &[Rc<Return>]| match all.iter_mut().find(|(va, _)| *va == to) {
            None => all.push((to, returns.to_vec())),
            Some((_, others)) => {
                for r in returns {
                    if !others.iter().any(|other| Rc::ptr_eq(other, r)) {
                        others.push(r.clone());
                    }
                }
            }
        };
        for (va, returns) in spots {
            let i = usize::from(self.layout.at[(va % PAGE) as usize].expect("a function"));
            let kind = self.layout.kinds[i];
            let behind = || (va & !(PAGE - 1)) + self.layout.starts[i + 1] as u64;
            let called = kind.goes_on().then(|| [Rc::new(Return { to: behind(), then: returns.clone() })]);
            for state in states {
                let Some(frame) = state.frame(walk, *va) else { continue };
                let f = &state.frames[frame][i];
                let near = |n: usize| (va & !(PAGE - 1)).wrapping_add_signed(f.near[n].into());
                match (kind, &called) {
                    _ if fuel < 0 => returns.iter().for_each(|r| add(r.to, &r.then)),
                    (Kind::Return, _) => returns.iter().for_each(|r| add(r.to, &r.then)),
                    (Kind::Jump | Kind::Head | Kind::Count, _) => add(near(0), returns),
                    (Kind::Branch, _) => add(near(usize::from(fuel & 1 == 0)), returns),
                    (Kind::JumpRegister | Kind::JumpMemory | Kind::PushReturn, _) => add(f.far, returns),
                    (Kind::Fall, _) => add(behind(), returns),
                    (Kind::Call, Some(called)) => add(near(0), called),
                    (Kind::CallRegister | Kind::CallMemory, Some(called)) => add(f.far, called),
                    _ => unreachable!("a part of a function goes on in the next page"),
                }
            }
        }
        all
    }

    fn expected(&self, spots: &[Spot], walk: &Walk, states: &[State]) -> String {
        let mut all = format!("in process {}, {} mode", walk.space, if walk.user { "user" } else { "kernel" });
        for (va, _) in spots {
            if *va == OVER {
                all += ", the walk's end";
                continue;
            }
            let _ = write!(all, ", at {va:x}");
            for state in states {
                let i = self.layout.at[(va % PAGE) as usize].map(usize::from);
                let _ = match (state.frame(walk, *va), i) {
                    (Some(frame), Some(i)) => write!(all, " {:x} (frame {frame})", state.frames[frame][i].number),
                    _ => write!(all, " a page fault"),
                };
            }
        }
        all
    }

    /// Looks at all that a guest left. The changes that a mistake is about, and what is wrong.
    fn compare(&self, g: &Guest, ends: &[End], late: bool, sums: &mut Sums) -> Option<String> {
        let logs: Vec<_> = (0..self.setup.cpus).map(|cpu| Log::read(g, cpu)).collect();
        let mut wrong = String::new();
        let mut around = None;
        for (cpu, log) in logs.iter().enumerate() {
            if let Err((i, answered, right)) = self.check(cpu, log, sums) {
                let _ = writeln!(wrong, "  vCPU {cpu} after its answer to change {answered}, at {i} of its log: {right} would be right");
                around.get_or_insert(answered);
                log.tell(self, i.saturating_sub(12)..i + 3, &mut wrong);
            }
        }
        if late || g.peek(ASTRAY) != 0 || ends.iter().any(|end| *end != End::Stopped) {
            let _ = writeln!(wrong, "  {}: {ends:x?}", if late { "it hangs" } else { "it ended early" });
        } else if wrong.is_empty() {
            for (cpu, log) in logs.iter().enumerate() {
                if log.answers.len() != CHANGES {
                    let _ = writeln!(wrong, "  vCPU {cpu} answered {} changes", log.answers.len());
                }
            }
            self.compare_memory(g, &mut wrong);
        }
        if wrong.is_empty() {
            return None;
        }
        // The others at that time, or at the end.
        for (cpu, log) in logs.iter().enumerate() {
            let answer = |number| log.answers.iter().find(|(n, _)| *n == number).map(|(_, at)| *at);
            let at = around.and_then(|n| answer(n + 1).or(answer(n))).unwrap_or(log.entries.len());
            let _ = writeln!(wrong, "  vCPU {cpu}, whose last answer was to change {}:", log.answers.last().map_or(0, |a| a.0));
            log.tell(self, at.saturating_sub(5)..at + 2, &mut wrong);
        }
        let around = around.unwrap_or_else(|| logs.iter().map(|l| l.answers.len()).max().unwrap_or(0));
        for number in around.saturating_sub(3)..(around + 2).min(self.told.len()) {
            let _ = writeln!(wrong, "  change {number}: {}", self.told[number]);
        }
        Some(wrong)
    }

    /// Nobody writes to page tables but the changes, and to code. A walk may set the bits that say so.
    fn compare_memory(&self, g: &Guest, wrong: &mut String) {
        for (at, right) in &self.last {
            let is = g.peek(*at);
            if (is ^ right) & !(ACCESSED | DIRTY) != 0 || right & !is != 0 {
                let _ = writeln!(wrong, "  the table entry at {at:x} is {is:x}, not {right:x}");
            }
        }
        for (frame, functions) in self.states.last().expect("the start").frames.iter().enumerate() {
            let mut is = vec![0; PAGE as usize];
            g.ram.read(FRAMES + PAGE * frame as u64, &mut is).expect("in RAM");
            for (kind, start) in self.layout.kinds.iter().zip(&self.layout.starts).filter(|(kind, _)| **kind == Kind::Count) {
                let end = start + encode(*kind, *start, &Function::default()).len();
                is[end - 4..end].fill(0);
            }
            if is != self.layout.page(functions) {
                let _ = writeln!(wrong, "  frame {frame} isn't what was written there last");
            }
        }
    }
}

fn number(name: &str) -> Option<u64> {
    std::env::var(name).ok()?.parse().ok()
}

#[test]
fn whatever_others_invalidate_no_stale_block_runs() {
    let first = number("SIMEE_X86_INVALIDATE_SEED").unwrap_or(1);
    let seeds = number("SIMEE_X86_INVALIDATE_SEEDS").unwrap_or(if full() { MANY_SEEDS } else { SEEDS });
    let mut sums = Sums::default();
    let (mut failed, mut ran_seeds, mut full_logs, mut evictions, mut invalidated, mut shared) = (0, 0, 0, 0, 0, 0);
    let mut wrong = String::new();
    for seed in first..first + seeds {
        if failed >= MOST_WRONG {
            break;
        }
        ran_seeds += 1;
        let made = make(seed);
        for mode in modes() {
            // Past the test's own standard error, which is lost with the process.
            let _ = writeln!(std::io::stderr(), "invalidate_smp: seed {seed}, {mode:?}");
            let run = |sums: &mut Sums| {
                let g = guest(mode, &made);
                let (ran, late) = g.run_or_stop(|| ());
                (made.compare(&g, &ran.ends, late, sums), late, g)
            };
            let (what, late, g) = run(&mut sums);
            for cpu in 0..made.setup.cpus {
                full_logs += g.peek(OWN + PAGE * cpu as u64 + FULL as u64);
                evictions += g.machine.counters(cpu).evictions;
                invalidated += g.machine.counters(cpu).invalidated;
                shared += g.machine.counters(cpu).shared_found;
            }
            let Some(what) = what else { continue };
            failed += 1;
            let more = if late { AGAIN_LATE } else { AGAIN };
            let again = (0..more).filter(|_| run(&mut Sums::default()).0.is_some()).count();
            let _ = writeln!(wrong, "seed {seed}, {mode:?}, and {again} times of {more} more: {:x?}\n{what}", made.setup);
        }
    }
    println!(
        "{} walks through {} functions with {} page faults; {} functions while they changed, {} answers in the middle of a walk; \
         {full_logs} logs full, {evictions} evictions, {invalidated} blocks taken away, {shared} times a shared one was found",
        sums.walks, sums.functions, sums.faults, sums.between, sums.midway
    );
    assert!(failed == 0, "{failed} runs of {ran_seeds} seeds were wrong\n{wrong}");
    // Without these the test would be about nothing. How often they happen is up to the host, so little is asked for.
    if (first, seeds) == (1, SEEDS) {
        assert!(sums.midway > 0 && sums.between > 0 && sums.functions > 10 * sums.faults);
        assert!(!engines().contains(&Engine::Translate) || evictions > 0 && invalidated > 0);
    }
    assert!(!engines().into_iter().any(shares) || seeds < SEEDS || shared > 0, "no block was shared");
}
