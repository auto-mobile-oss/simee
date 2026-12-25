//! Temporary: what a link to another page costs, before and after.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]
#![allow(dead_code, clippy::all, unused_imports)]
mod rig;
use std::arch::asm;
use std::io::Read;
use std::os::fd::FromRawFd;
use std::sync::Arc;
use std::time::Instant;
use emu_hvf::GuestRam;
use emu_x86cache::{BlockId, Cache, Grace, Inside, Link, Linked, Patch};
use emu_x86cpu::CodeMode;
use emu_x86dec::Model;
use emu_x86gen::{HostCpu, Key, Point, Unit, generate};
use emu_x86walk::Access;
use rig::{USER, USER_PAGE, cpu_name, put};
use simee_emu_x86run::{Area, Blocks, CodeMemory, Left, Memory, Remote};

/// Nanoseconds of one cycle: a chain of dependent adds.
fn cycle() -> f64 {
    let start = Instant::now();
    // SAFETY: registers only.
    unsafe {
        asm!("2:", ".rept 100", "add rax, rdx", ".endr", "dec rcx", "jnz 2b",
             inout("rcx") 100_000u64 => _, inout("rax") 0u64 => _, in("rdx") 1u64);
    }
    start.elapsed().as_nanos() as f64 / 10_000_000.0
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
    fn write(&self, id: BlockId, at: u32, code: &[u8]) {
        self.0.write_block(id, at, code);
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
                let (link, host) = (Link { from: id, exit, to: block.id }, Host(&self.code, self.area.remote()));
                if self.cache.link(link, &host) == Linked::Later {
                    self.cache.link_all(&[link], &host);
                }
            }
            match self.area.run(&self.code, &self.memory, &Found(&self.cache, &inside, &self.memory), block) {
                Left::NoBlock { from: exit } => from = exit,
                left => return left,
            }
        }
    }
}

/// The CPU's own count of this thread's cycles outside the kernel, where the host lets a program have it.
struct Counted(Option<std::fs::File>);

impl Counted {
    fn new() -> Counted {
        // perf_event_open(2): struct perf_event_attr up to PERF_ATTR_SIZE_VER0. PERF_TYPE_HARDWARE and PERF_COUNT_HW_CPU_CYCLES are
        // both 0; bits 5 and 6 of the flags at 40 are exclude_kernel and exclude_hv.
        let mut attr = [0u64; 8];
        attr[0] = 64 << 32;
        attr[5] = 3 << 5;
        // SAFETY: a system call that reads `attr`, for this thread on any CPU, in no group.
        let fd = unsafe { libc::syscall(libc::SYS_perf_event_open, attr.as_ptr(), 0, -1, -1, 0 as libc::c_ulong) };
        // SAFETY: a file that was just opened and that nothing else has.
        let file = (fd >= 0).then(|| unsafe { std::fs::File::from_raw_fd(fd as i32) });
        let counts = Counted(file);
        // A virtual machine may have the counter and never count.
        let before = counts.now();
        cycle();
        Counted(if counts.now() > before { counts.0 } else { None })
    }

    fn now(&self) -> Option<u64> {
        let mut count = [0; 8];
        self.0.as_ref()?.read_exact(&mut count).ok()?;
        Some(u64::from_le_bytes(count))
    }

    /// The cycles and nanoseconds `f` takes. Without the counter a cycle is what an `add` takes right before and after.
    fn time(&self, f: &mut dyn FnMut()) -> (f64, f64) {
        let one = if self.0.is_none() { cycle() } else { 0.0 };
        let (count, start) = (self.now(), Instant::now());
        f();
        let ns = start.elapsed().as_nanos() as f64;
        match (count, self.now()) {
            (Some(from), Some(to)) => ((to - from) as f64, ns),
            _ => (ns / ((one + cycle()) / 2.0), ns),
        }
    }
}

/// The latency of `imul`, 3 cycles on every CPU this is for, by the clock that [`cycle`] makes: how far to trust it.
fn multiply() -> f64 {
    let start = Instant::now();
    // SAFETY: registers only.
    unsafe {
        asm!("2:", ".rept 100", "imul rax, rdx", ".endr", "dec rcx", "jnz 2b",
             inout("rcx") 30_000u64 => _, inout("rax") 3u64 => _, in("rdx") 5u64);
    }
    start.elapsed().as_nanos() as f64 / 3_000_000.0
}

fn median(mut all: Vec<f64>) -> f64 {
    all.sort_by(f64::total_cmp);
    all[all.len() / 2]
}

/// Something to time.
struct Arm {
    what: String,
    /// How many of what the numbers are for are in one call of `run`.
    per: f64,
    run: Box<dyn FnMut()>,
}

/// Times all of them in turn, three rounds of 9 each, and prints the medians: cycles of each round, of all three, and nanoseconds.
fn three_rounds(arms: &mut [Arm]) -> Vec<f64> {
    let counted = Counted::new();
    let how = if counted.0.is_some() { "counted by the CPU" } else { "of a chain of adds" };
    println!("CPU\t{}\t{:.3} ns a cycle, {how}; imul {:.2} cycles", cpu_name(), cycle(), multiply() / cycle());
    let mut rounds: Vec<Vec<(f64, f64)>> = arms.iter().map(|_| Vec::new()).collect();
    for _ in 0..3 {
        for (arm, rounds) in arms.iter_mut().zip(&mut rounds) {
            // Translates and links what isn't yet, and fills the CPU's caches.
            (arm.run)();
            let all: Vec<(f64, f64)> = (0..9).map(|_| counted.time(&mut *arm.run)).collect();
            let of = |f: fn(&(f64, f64)) -> f64| median(all.iter().map(f).collect()) / arm.per;
            rounds.push((of(|a| a.0), of(|a| a.1)));
        }
    }
    let print = |(arm, rounds): (&Arm, &Vec<(f64, f64)>)| {
        let cycles = median(rounds.iter().map(|r| r.0).collect());
        let each: Vec<String> = rounds.iter().map(|r| format!("{:.2}", r.0)).collect();
        println!("{}\t{cycles:.2} cycles\t({})\t{:.2} ns", arm.what, each.join(" "), median(rounds.iter().map(|r| r.1).collect()));
        cycles
    };
    arms.iter().zip(&rounds).map(print).collect()
}

/// The guest's code as it is, for the CPU to run: what the same instructions cost without a translator.
struct Native(*mut u8);

impl Native {
    fn new(image: &Image) -> Native {
        let mut bytes = image.bytes.clone();
        // `hlt` is where the guest's ends, and `ret` where this does.
        bytes[(image.stop - CODE) as usize] = 0xc3;
        // SAFETY: a new mapping, written before it is made executable, and never unmapped.
        unsafe {
            let (rw, private) = (libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS);
            let at = libc::mmap(std::ptr::null_mut(), bytes.len(), rw, private, -1, 0);
            assert_ne!(at, libc::MAP_FAILED);
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), at.cast(), bytes.len());
            assert_eq!(libc::mprotect(at, bytes.len(), libc::PROT_READ | libc::PROT_EXEC), 0);
            Native(at.cast())
        }
    }

    /// Runs it with these registers but rsp, by number.
    fn run(&self, gpr: &[u64; 16]) {
        // SAFETY: the test's own code. It balances the stack, touches no other memory, and changes no registers but these.
        unsafe {
            asm!(
                "push rbx", "push rbp", "push rcx",
                "mov rcx, [rax + 8]", "mov rdx, [rax + 16]", "mov rbx, [rax + 24]", "mov rbp, [rax + 40]",
                "mov rsi, [rax + 48]", "mov rdi, [rax + 56]", "mov r8, [rax + 64]", "mov r9, [rax + 72]",
                "mov rax, [rax]",
                "call qword ptr [rsp]",
                "lea rsp, [rsp + 8]", "pop rbp", "pop rbx",
                inout("rax") gpr.as_ptr() => _, inout("rcx") self.0 => _, out("rdx") _, out("rsi") _, out("rdi") _,
                out("r8") _, out("r9") _, out("r10") _, out("r11") _,
            );
        }
    }
}

/// The guest's registers for a run of `turns`: rbx counts them, rsp and rsi point at data.
fn registers(turns: u64) -> [u64; 16] {
    let mut gpr = [0; 16];
    (gpr[2], gpr[3], gpr[4], gpr[6]) = (1, turns, DATA + 0x800, DATA + 0x2000);
    gpr
}

/// Runs a guest's loop from the start to its end.
fn turn(guest: &mut Guest, gpr: &[u64; 16]) {
    let s = guest.area.registers_mut();
    (s.gpr, s.rip) = (*gpr, CODE);
    assert_eq!((guest.run(), guest.area.registers().rip), (Left::Interpret, guest.image.stop));
}

/// The same code translated and as it is.
fn both(what: &str, image: &Image, turns: u64, per_turn: u64) -> [Arm; 2] {
    let (mut guest, native, gpr) = (Guest::new(image), Native::new(image), registers(turns));
    let per = (turns * per_turn) as f64;
    [
        Arm { what: format!("{what}, translated"), per, run: Box::new(move || turn(&mut guest, &gpr)) },
        Arm { what: format!("{what}, natively"), per, run: Box::new(move || native.run(&gpr)) },
    ]
}

/// lea rax, [rax + rdx]: leaves the flags, so that they are in the host's only.
const LEA: &[u8] = &[0x48, 0x8d, 0x04, 0x10];
/// add rax, rdx: they can be worked out again.
const ADD: &[u8] = &[0x48, 0x01, 0xd0];
/// The first with cmp edx, 1 behind it, which is true.
const COMPARE: &[u8] = &[0x48, 0x8d, 0x04, 0x10, 0x83, 0xfa, 1];

/// `count` blocks of `body`, block `n` at `place(n)`, that end in what `leave` puts there, to go to the next. Then the loop's end, at
/// `place(count)`.
fn chain(count: u64, body: &[u8], place: impl Fn(u64) -> u64, leave: impl Fn(&mut Image, u64, u64)) -> Image {
    let mut image = Image::default();
    for n in 0..count {
        let at = image.put(place(n), body);
        leave(&mut image, at, place(n + 1));
    }
    image.again(place(count), CODE);
    image
}

/// What it costs to get from one block to the next, by every way the generator and the runtime have. Each block is an instruction
/// or two, so "a block" is that and an exit; the same instructions in one block come first.
#[test]
#[ignore = "a measurement"]
fn speed_of_links() {
    const TURNS: u64 = 20_000;
    let by = |opcode: &'static [u8]| {
        move |image: &mut Image, at, to| {
            image.near(at, opcode, to);
        }
    };
    let jump = by(&[0xe9]);
    // To the page after, at another place in it, and at last back to the first.
    let pages = |n: u64| if n == 8 { CODE + 0x800 } else { CODE + n * 0x1040 };
    let mut arms = Vec::new();
    for (name, body) in [("lea", LEA), ("add", ADD), ("lea and cmp", COMPARE)] {
        let mut image = Image::default();
        let at = image.put(CODE, &body.repeat(8));
        image.again(at, CODE);
        arms.extend(both(&format!("{name}: no exit"), &image, TURNS, 8));
        if body == COMPARE {
            // jne, which leads to a `hlt`, and je
            let (not_taken, taken) = (by(&[0x0f, 0x85]), by(&[0x0f, 0x84]));
            let len = body.len() as u64 + 6;
            let mut image = chain(8, body, |n| CODE + n * len, |image, at, to| not_taken(image, at, to + 0x400));
            image.put(CODE + 0x400, &[0xf4].repeat(0x100));
            arms.extend(both("a branch not taken", &image, TURNS, 8));
            arms.extend(both("a branch taken, forward in the page", &chain(8, body, |n| CODE + n * 64, taken), TURNS, 8));
            arms.extend(both("a branch taken, to another page", &chain(8, body, pages, taken), TURNS, 8));
            continue;
        }
        arms.extend(both(&format!("{name}: a jump forward in the page"), &chain(8, body, |n| CODE + n * 64, jump), TURNS, 8));
        // From the first to the highest, down to the lowest, and from there forward to the loop's end: 8 of 10 blocks poll.
        let down = |n: u64| CODE + [0, 8, 7, 6, 5, 4, 3, 2, 9][n as usize] * 64;
        arms.extend(both(&format!("{name}: a jump back in the page, 6 of 8"), &chain(8, body, down, jump), TURNS, 8));
        arms.extend(both(&format!("{name}: a jump to another page"), &chain(8, body, pages, jump), TURNS, 8));
    }
    three_rounds(&mut arms);
}

