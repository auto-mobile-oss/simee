//! The code generator of simee's own CPU translator (#4827, docs/design/x86-translator.md sections 1
//! to 3 and 8): a block of guest code in, x86-64 host bytes out, with what the cache needs to link the
//! block and the runtime to find the guest instruction behind a fault. It emits bytes and runs none, so
//! it builds and is tested on every host.
//!
//! [`generate`] translates 64-bit code: integer, SSE, MMX and x87 instructions. A block ends before an instruction it
//! doesn't know, through [`area::stub::LEAVE`]. Not built yet: one check for several accesses (`group.rs`).
//!
//! # The contract with the runtime
//!
//! `emu-x86run` enters blocks, and its stubs are where a block goes when it can't go on alone. This is
//! all either side may assume of the other. [`area`] has the offsets.
//!
//! ## What is live where
//!
//! | Host | Holds, at a block's entry, at every exit, and at every call of a stub |
//! |---|---|
//! | rax rcx rdx rbx rbp rsi rdi r8 r9 r12 r14 r15 | the guest register of that name |
//! | r13 | guest rsp |
//! | r10, r11 | nothing, or what the stub called takes |
//! | rsp | the host's stack of return addresses. Only `call` and `ret` move it |
//! | GS base | the vCPU's area, in the view of the current PCID |
//! | CF PF AF ZF SF OF | at an entry and an exit, the guest's; elsewhere where the [`Point`] says |
//! | DF, TF, AC | 0. The guest's are in `CpuState::rflags` |
//! | xmm0 to 15, MXCSR, x87 | the guest's |
//!
//! Guest r10, r11 and r13 are always in their slots of `CpuState::gpr`, and so is every bit of RFLAGS
//! but the six. The slots of the other registers, `CpuState::rip` and the six flags in
//! `CpuState::rflags` are stale while generated code runs, and any stub may overwrite them.
//!
//! In the middle of a guest instruction a block may keep a guest register elsewhere (rax while it saves
//! flags). It has to be home again at each call of a stub and at each host instruction that can fault.
//! [`area::SPILL`] is the generator's own: no stub touches it, not even one that goes out to Rust. Nothing
//! in it outlives the block.
//!
//! ## Stubs
//!
//! A stub's address is in the area, at the offsets [`area::stub`] names: `call gs:[area::stub::MISS]`,
//! 8 bytes. A `call` pushes on the host's return stack, like any guest call; the stack needs no
//! alignment, and running off its end is the runtime's to repair. What a stub is told goes in r10 and r11.
//!
//! | Stub | Reached by | r10 | r11 | Comes back |
//! |---|---|---|---|---|
//! | [`MISS`](area::stub::MISS) | `call` | linear address | [`area::access`] | with the host address |
//! | [`POLL`](area::stub::POLL) | `call` | | | with everything as it was |
//! | [`INTERPRET`](area::stub::INTERPRET) | `call` | | | never |
//! | [`EXIT`](area::stub::EXIT) | `call` | the exit's number, and [`SHARED_EXIT`] | guest address to go to | never |
//! | [`X87`](area::stub::X87) | `call` | | | with everything as it was |
//! | [`STRING`](area::stub::STRING) | `call` | the offset of the TLB | the access word of an element | see below |
//! | [`COMPARE`](area::stub::COMPARE) | `call` | the offset of the TLB | the access word of an element | see below |
//! | [`LEAVE`](area::stub::LEAVE) | `jmp` | | guest address of an instruction for the interpreter | never |
//! | [`INDIRECT`](area::stub::INDIRECT) | `jmp` | the block's `CodeMode` bits | guest address to go to | never |
//! | [`SYSCALL`](area::stub::SYSCALL) | `jmp` | | | never |
//! | [`SYSRET`](area::stub::SYSRET) | `jmp` | | guest rcx | never |
//!
//! After one that never comes back the block needs no code. Every stub leaves the guest's registers,
//! xmm, MXCSR, x87, [`area::SPILL`] and [`area::SAVED_FLAGS`] as they were. r10, r11 and the host's
//! flags are lost, except that `POLL` gives the flags back, `X87` gives back all three and `COMPARE` has the flags as its result.
//!
//! **The CPU has the guest's x87 and MMX registers only after `X87`**: a block calls it before its first instruction that uses
//! them, whatever ran before the block. They then stay to the block's end, also when a call of `MISS` or `POLL` comes back. So a guest
//! that doesn't use them doesn't pay for them when it goes in and out.
//!
//! ## `syscall` and `sysretq`
//!
//! What they do depends on registers that only the interpreter changes. The runtime works that out when one has changed, and
//! says in [`area::SYSCALL_MODE`] and [`area::SYSRET_MODE`] which mode they lead to, or 0 when the interpreter has to run them.
//! `SYSCALL` takes over with guest rcx written already and the flags in the host's. `SYSRET` takes them from guest r11, so the
//! host's are free. Before that the block looks that guest r11 has none of the bits in [`area::HELD_FLAGS`], and that
//! rcx is canonical. Both stubs then go on as `INDIRECT` does.
//!
//! ## `rep movs` and `rep stos`
//!
//! `STRING` runs one with 64-bit addresses, a page's piece at a time, on what the first-level TLB has. It moves guest rcx, rsi and
//! rdi with each piece, so the guest's state is right whenever it comes back, which it does in one of three ways:
//!
//! - ZF is 1: the count ran out.
//! - ZF is 0 and r11 isn't 0: a page isn't in the TLB, and r10 and r11 are what `MISS` takes for it. The block calls that and `STRING`
//!   again. Two pages may share an entry, so it doesn't do this for ever.
//! - ZF is 0 and r11 is 0: it is the interpreter's. DF is on, an element crosses a page, or somebody wants the vCPU.
//!
//! r10 and r11 are lost otherwise.
//!
//! ## `repe cmps` and `repne scas`
//!
//! `COMPARE` is to them what `STRING` is to those, but their flags are the last comparison's, or the ones before if the count was 0.
//! So it takes the guest's flags in the host's, and r11 says how it came back:
//!
//! - r11 is 0: it is done, and the host's flags are the guest's.
//! - r11 is 1: it is the interpreter's, as with `STRING`.
//! - Anything else: r10 and r11 are what `MISS` takes for a page that isn't in the TLB.
//!
//! But for the first the flags are the ones it was called with, since the instruction has written none yet.
//!
//! ## `sti`
//!
//! Interrupts wait for one more instruction, and so does everything here: `CpuState::blocked` says so while that instruction runs,
//! unless it can neither fault nor leave the block. The vCPU's loop takes no interrupt then and has the interpreter finish it.
//!
//! ## Memory
//!
//! The check is the design's section 2, and `emu_x86math::check` in Rust. When it fails:
//!
//! ```text
//! slow: lea  r10, [guest address]          ; again: see below
//!       mov  r11d, area::access(mode, size, write, kept)
//!       call gs:[area::stub::MISS]
//!       jmp  done                          ; to just after `mov r11, gs:[r11 + TABLE + 16]`
//! ```
//!
//! `MISS` answers as a check that passed: r10 is the offset in the page and r11 the host page, so the
//! access is at `[r10 + r11]`. Go on with the access, not with the check: a page of the other table, when
//! kernel code may touch both, never passes the check. The flags are lost, as after the check itself.
//!
//! - **Compute the address again.** Recovering it from r10 and the tag isn't allowed.
//! - **An address that was checked is good until the next call of a stub**, whichever stub. Rust may have run, and
//!   another vCPU may have been told that this one is done with the page. An instruction with two
//!   memory operands makes its first access before it checks for the second, or checks again.
//! - **A locked access that crosses a cache line is the interpreter's**, which runs it with the other vCPUs stopped.
//!   Generated code never makes one: on the host it would be a split lock.
//! - When there is no translation, the runtime leaves the block with the state before the instruction.
//!   Once there is one, `MISS` returns as if nothing had happened.
//! - **An instruction is never skipped inside a block.** One that the interpreter runs instead (MMIO, an
//!   access that crosses a page, a write to code) is followed by the block for the next RIP, found
//!   or translated.
//!
//! ## The kept stack entry
//!
//! [`area::STACK_ENTRY`] holds one page for accesses off rsp: the first entry for code of CPL 0 to 2, the
//! second for CPL 3.
//!
//! ```text
//! lea  r10, [r13 - 8]
//! xor  r10, gs:[STACK_ENTRY]               ; one tag, for reads and writes
//! cmp  r10, 4096 - size
//! ja   slow                                ; with KEPT in the access word
//! add  r10, gs:[STACK_ENTRY + 16]
//! mov  [r10], rax
//! ```
//!
//! - It has **one tag, for both directions**: the runtime keeps a page only when it may be written. Were
//!   only the write tag empty, a write through it would still find the page's host address.
//! - Its empty tag is [`area::KEPT_EMPTY`], a page that is never canonical, and its host page is then one
//!   nobody can access. An access to that very page passes the check and faults on the host; the runtime
//!   has the interpreter run the instruction, which raises #SS or #GP. **So every access through
//!   the kept entry can fault, and needs a [`Point`]** that is right at the access itself.
//! - With `kept` in the access word, `MISS` fills the entry when the page allows it. It returns
//!   the address either way: `done` then comes after the `add`, and the slow path adds r11 to r10
//!   before it jumps there, or makes the access itself.
//!
//! ## Points
//!
//! The runtime looks up a host address with `Cache::point`, which answers with the last [`Point`] at
//! or before it. For a fault that is the address of the faulting instruction; for a stub that was called,
//! **the last byte of the `call`** (the return address less 1), so a point placed right after a call
//! doesn't claim it.
//!
//! - It gives RIP (`Key::pc + guest`) and where the six flags are. The state has to be the one before
//!   that guest instruction; it runs again from its start, by the interpreter or as a new block.
//! - Points are needed where `MISS`, `POLL` or `INTERPRET` is called, at each access through the kept
//!   entry, and at each host instruction that can raise #DE, #XM, #MF or a misaligned operand's #GP.
//!   `EXIT`, `LEAVE` and `INDIRECT` need none: RIP is r11, and the flags are the host's. `X87` always comes back.
//! - [`FlagsAt::Host`] means the host's flags as they are at the faulting instruction or at the `call`. After a
//!   check has compared they are no longer the guest's.
//! - [`FlagsAt::Saved`] means [`area::SAVED_FLAGS`], in the form `lahf` and `seto al` give:
//!   AH as `lahf` leaves it, AL 0 or 1. `add al, 0x7f` and `sahf` bring them back.
//! - [`FlagsAt::Added`] is an `add`. Subtracting a constant isn't adding its opposite: CF and AF differ.
//! - A `Reg` in a record is numbered as the guest's: 4 is guest rsp, whichever host register has it.
//!
//! ## Polls
//!
//! ```text
//!       cmp  dword ptr gs:[area::REQUEST], 0
//!       jne  slow                          ; or without flags, as the design's section 1 says
//! slow: call gs:[area::stub::POLL]
//!       jmp  on                            ; past the poll
//! ```
//!
//! A poll belongs to the branch it guards and comes before anything the branch does (a call's push, a
//! return's change of rsp): its [`Point`] names the branch, which runs again if the vCPU has something
//! else to do first. **An exit without a poll before it goes to a higher address of the same page**, so there
//! is no loop without one; behind a returned call the callee's `ret` was the poll. `POLL` gives the host's flags back as they were at the `call`.
//!
//! ## Exits
//!
//! - An exit's **number is its index in [`Unit::exits`]**. Its displacement, as emitted, leads to a landing
//!   in the same unit, out of line. Linking overwrites it, and unlinking restores it: the cache
//!   reads the landing's place from the code it is given.
//! - A landing asks for the link. It arrives with the guest's flags in the host's, and keeps them:
//!
//!   ```text
//!   mov  r11, [the target's guest address]
//!   mov  r10d, [the exit's number]
//!   call gs:[area::stub::EXIT]
//!   ```
//!
//! - A guest call's exit is a host `call` to the target or its landing. The return address it pushed stays
//!   on the stack below what the landing pushes, and is there when the callee returns.
//! - An exit goes to a block **for the same `CodeMode`**. After an instruction that changed the mode (`stac`,
//!   `clac`) the block goes on in the new one, and leaves through `INDIRECT` with it, unless it is back in its own.
//! - **An indirect target is canonical** when it gets to `INDIRECT` or a host `ret`: generated code looks, and leaves
//!   the instruction to the interpreter otherwise. Going to one that isn't is #GP at the branch, with rsp as it was.
//! - `INDIRECT` looks in the jump cache for the address and the mode, and polls: the code before it needs no
//!   poll. Code that looks for itself has to poll.
//! - A guest's `ret` polls, reads the guest's return address into r11, moves r13, puts its `CodeMode` bits in r10d
//!   and runs the host's `ret`, with the guest's flags in the host's. It arrives behind some host `call`,
//!   not necessarily the matching one. The code there may go on only if **r11 is the address it expects and
//!   r10d its own mode**, since the callee may have changed the mode; then it goes on through an
//!   exit of its own. Otherwise it jumps to `INDIRECT` with r10 and r11 as they came. At
//!   the stack's end the runtime has put an address that does so.
//! - **Another page's number is checked by the block that is entered**, not before the jump: a constant there
//!   couldn't be patched as one with the displacement. An exit to another page is linked to the target's
//!   outer entry (`Unit::outer`), which compares [`area::page_offset`] in the
//!   table for its CPL with its own page's number, keeps the guest's flags, and goes on to the block's start.
//!   When they differ it jumps to `INDIRECT` with its own address and mode. **0 is no page's number.**
//! - The exit behind a returned call is one to another page (`ExitKind::OtherPage`) even when it isn't: the
//!   callee may have changed what is mapped here.

mod alu;
mod count;
mod emit;
mod flags;
mod flow;
mod group;
mod link;
mod mem;
mod regs;
pub mod size;
mod vector;

pub use count::Tally;
pub use emu_x86math::{FlagsAt, Point, Term};
pub use flags::Counts;

use std::cell::Cell;

use alu::{Decoded, Effect, Kind, Raw, Shape};
use emit::Asm;
use emu_x86cpu::{CodeMode, CodeSize};
use emu_x86dec::{Fault, MAX_LEN, Mode, Model, Op, Reader};
use flags::Flags;
use flow::OutOfLine;

/// What a block is found by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    /// The linear address of its first instruction.
    pub pc: u64,
    /// The physical page's address.
    pub frame: u64,
    pub mode: CodeMode,
}

/// The virtual page that a shared block's key says: any that no 32-bit constant holds.
pub const SHARED_PAGE: u64 = 1 << 40;
/// Where links lead to in a shared block. Its start is for who comes from elsewhere, with the block's address in r11.
pub const SHARED_INNER: u32 = 16;
/// With the exit's number in r10: a shared block's. Bits 28:16 have the mode if it is user code, for the jump cache: between a shared block
/// and one of an address there are no links, and this is the way.
pub const SHARED_EXIT: u32 = 1 << 31;

/// The key of the block that has `key`'s code at every address. `None` where there can't be one: it is for user code, away from the end of
/// its half, so that every address relative to its own is canonical.
pub fn shared_key(key: &Key) -> Option<Key> {
    const REACH: u64 = (1 << 31) + 2 * emu_x86math::PAGE;
    let is = key.mode.cpl() == 3 && key.mode.size() == CodeSize::Bits64 && key.pc < (1 << 47) - REACH;
    let pc = SHARED_PAGE + key.pc % emu_x86math::PAGE;
    is.then_some(Key { pc, frame: key.frame, mode: CodeMode(key.mode.0 | CodeMode::SHARED) })
}

/// Host instructions the generator may use besides x86-64-v2, and what else is one choice for all blocks.
#[derive(Clone, Copy, Debug, Default)]
pub struct HostCpu {
    pub bmi2: bool,
    /// A guest's TSC is the host's and `CpuState`'s offset. Without it `rdtsc` is the interpreter's.
    pub tsc: bool,
    /// The host's CPUs' counters are a little apart: a read that is ordered after what comes before it first lets [`APART`] counts pass.
    pub waits: bool,
    /// Blocks count their runs and exits: [`Tally`].
    pub count: bool,
}

/// With [`HostCpu::waits`]: how many counts lie between what comes before an ordered read of the counter and the value that it gives. What the
/// guest knows of another vCPU's counter by then is that much older, and a word from there takes some 50 more: so it doesn't see its time go back
/// while the host's CPUs are apart by less. Below 128, for an immediate of one byte.
pub const APART: u8 = 64;

/// A block's host code, before it has an address.
#[derive(Clone, Debug, Default)]
pub struct Unit {
    pub code: Vec<u8>,
    /// Bytes of guest code it came from, from [`Key::pc`] on.
    pub source_len: u16,
    pub exits: Vec<Exit>,
    /// In order of `host`: from here on, a fault belongs to this guest instruction.
    pub points: Vec<Point>,
    /// Where links from another page arrive, an offset in `code`: it compares the number of the block's own page
    /// with the vCPU's current one, and goes on to the block's start. `None`: only its own page links to it.
    pub outer: Option<u32>,
}

/// A place the block goes on from, unlinked until the cache patches it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exit {
    /// Offset of the 32-bit displacement to patch, a multiple of 4. As emitted it leads to the exit's
    /// landing, which calls [`area::stub::EXIT`].
    pub at: u32,
    pub kind: ExitKind,
    /// The guest address it goes to; 0 for [`ExitKind::Return`] and [`ExitKind::Indirect`].
    pub target: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitKind {
    SamePage,
    OtherPage,
    Return,
    Indirect,
}

/// The first instruction can't be translated: interpret it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Interpret;

/// The most guest instructions in a block.
pub const MAX_INSTRUCTIONS: usize = 64;

/// Translates from `key.pc`, whose bytes up to the end of the page are `source`. `page` is the number of
/// its page, for [`Unit::outer`].
pub fn generate(host: HostCpu, model: &Model, key: &Key, page: Option<u32>, source: &[u8], out: &mut Unit) -> Result<(), Interpret> {
    generate_counting(host, model, key, page, source, out, &mut Counts::default())
}

/// The next page, for an instruction that goes on there.
#[derive(Clone, Copy, Debug)]
pub struct Beyond<'a> {
    /// The page's number, for the block's own mode.
    pub number: u32,
    /// Where the page is in the host, as long as any block runs.
    pub host: u64,
    /// Its first bytes.
    pub bytes: &'a [u8],
}

/// Translates the one instruction at `key.pc`, whose first bytes, up to the end of the page, are `source`, and which goes on in the next.
///
/// Nobody watches the second page for this block, so the block looks each time it runs: the page has to have its number, which it loses with
/// its mapping, and the instruction's bytes there have to be these. If not, the instruction is the interpreter's this time.
pub fn generate_across(
    host: HostCpu,
    model: &Model,
    key: &Key,
    page: Option<u32>,
    source: &[u8],
    beyond: Beyond<'_>,
    out: &mut Unit,
) -> Result<(), Interpret> {
    generate_any(host, model, key, page, source, Some(beyond), out, &mut Counts::default())
}

/// [`generate`], adding to `counts` how it kept the guest's flags.
pub fn generate_counting(
    host: HostCpu,
    model: &Model,
    key: &Key,
    page: Option<u32>,
    source: &[u8],
    out: &mut Unit,
    counts: &mut Counts,
) -> Result<(), Interpret> {
    generate_any(host, model, key, page, source, None, out, counts)
}

#[allow(clippy::too_many_arguments)]
fn generate_any(
    host: HostCpu,
    model: &Model,
    key: &Key,
    page: Option<u32>,
    source: &[u8],
    beyond: Option<Beyond<'_>>,
    out: &mut Unit,
    counts: &mut Counts,
) -> Result<(), Interpret> {
    let shared = key.mode.has(CodeMode::SHARED);
    let key = &Key { mode: key.mode.own(), ..*key };
    if key.mode.size() != CodeSize::Bits64 || key.mode.has(CodeMode::ALIGN) {
        return Err(Interpret);
    }
    let mut kept = KEPT.take();
    let both;
    let (code, most) = match beyond {
        None => (source, MAX_INSTRUCTIONS),
        Some(b) => {
            both = [source, b.bytes].concat();
            (&both[..], 1)
        }
    };
    let unknown = decode(host, model, key, code, most, &mut kept.block);
    let Kept { mut block, cold } = kept;
    if block.is_empty() || shared && !make_near(&mut block) || beyond.is_some() && block[0].insn.len() <= source.len() {
        KEPT.set(Kept { block, cold });
        return Err(Interpret);
    }
    out.code.clear();
    out.exits.clear();
    out.points.clear();
    counts.blocks += 1;
    counts.instructions += block.len() as u64;
    let mut g = Gen {
        host,
        asm: Asm { code: &mut out.code, shared, far: false, bill: [0; size::PARTS], now: size::Part::Work, since: 0 },
        exits: &mut out.exits,
        points: &mut out.points,
        counts,
        key,
        flags: Flags::HOST,
        guest: 0,
        kept: false,
        mode: key.mode,
        held: false,
        x87: false,
        fenced: false,
        moved: 0,
        seen: Vec::new(),
        cold,
    };
    if shared {
        g.shared_start();
    }
    g.tally_block(&block);
    let counted = g.count_runs();
    g.counts.block = counted.map_or(0, |n| n + 1);
    g.counts.set_by = u32::MAX;
    let stood = *g.counts;
    if let Some(b) = beyond {
        g.goes_on(&b, block[0].insn.len() - source.len());
    }
    let mut ended = false;
    for (i, d) in block.iter().enumerate() {
        if let Kind::Flow(flow) = d.shape.kind {
            g.branch(d, flow);
            ended = true;
        } else {
            g.instruction(d, block.get(i + 1));
            g.fenced |= matches!(d.insn.op(), Op::Lfence | Op::Mfence);
            if d.shape.kind != Kind::Release {
                g.let_go();
            }
        }
        g.forget(d);
        g.guest += d.insn.len() as u16;
    }
    // Of its own page.
    out.source_len = g.guest.min(source.len() as u16);
    // What an `sti` holds back waits for the next instruction, which isn't here.
    if unknown || g.held {
        g.tally(Tally::Interpret, 1);
        g.interpret();
    } else if !ended {
        g.fall_through(key.pc.wrapping_add(g.guest.into()));
    }
    g.counts.hot += u64::from(g.asm.here());
    g.mode = key.mode;
    let outer = page.filter(|_| !shared).map(|number| g.outer(number));
    let hot = g.asm.here();
    g.finish();
    g.asm.turn(size::Part::Work);
    if let Some(n) = counted {
        g.describe(n, &block, &stood, hot, outer.unwrap_or(hot));
    }
    g.cold.clear();
    let far = g.asm.far;
    KEPT.set(Kept { block, cold: g.cold });
    out.outer = outer;
    if far { Err(Interpret) } else { Ok(()) }
}

/// Has the block's accesses relative to RIP go by the area's word. False where one is relative to EIP: that is no distance from its page.
fn make_near(block: &mut [Decoded]) -> bool {
    for d in block {
        let Some(m) = d.insn.mem().filter(|m| m.rip_relative) else { continue };
        if m.addr_size == 4 {
            return false;
        }
        if let Some((place, _)) = &mut d.shape.memory
            && let mem::Place::Fixed(va) = *place
        {
            *place = mem::Place::Near(va);
        }
    }
    true
}

/// Room for a block's parts, which the next one uses again.
#[derive(Default)]
struct Kept {
    block: Vec<Decoded>,
    cold: Vec<OutOfLine>,
}

thread_local! {
    static KEPT: Cell<Kept> = const { Cell::new(Kept { block: Vec::new(), cold: Vec::new() }) };
}

/// Whether the last `left` bytes of `source`, which no instruction is in, begin one that goes on in the next page.
#[cold]
fn goes_on(model: &Model, key: &Key, source: &[u8], left: usize) -> bool {
    let end = key.pc.wrapping_add(source.len() as u64);
    let last = &source[source.len() - left..];
    end.is_multiple_of(emu_x86math::PAGE)
        && left < MAX_LEN
        && matches!(emu_x86dec::decode(model, Mode::Bits64, last, end.wrapping_sub(left as u64)), Err(Fault::NeedMore))
}

/// Leaves the block's instructions in `block`, `most` at the most, and says whether it ends before one that is the interpreter's. One that
/// goes on in the next page has a block of its own.
fn decode(host: HostCpu, model: &Model, key: &Key, source: &[u8], most: usize, block: &mut Vec<Decoded>) -> bool {
    block.clear();
    let mut left = source.len();
    let mut reader = Reader::new(model, source, key.pc);
    let mut unknown = false;
    while left > 0 && block.len() < most {
        unknown = true;
        let Some(insn) = reader.next() else {
            unknown = !goes_on(model, key, source, left);
            break;
        };
        let raw = Raw::new(&insn);
        let shape = if vector::is_one(&insn, &raw) { vector::shape(key.mode, &insn, &raw) } else { Shape::new(&insn, &raw) };
        let Some(shape) = shape else { break };
        let counts = matches!(shape.kind, Kind::Counter { .. });
        if counts && (!host.tsc || key.mode.has(CodeMode::NO_TSC)) || key.mode.cpl() != 0 && shape.privileged() {
            break;
        }
        unknown = false;
        left -= insn.len();
        let ends = matches!(shape.kind, Kind::Flow(_));
        block.push(Decoded { insn, raw, shape, flags_wanted: true });
        if ends {
            break;
        }
    }
    // Backward: are the flags after an instruction seen by anything before all of them are overwritten?
    // Whatever can fault or leave sees them, and so does the next block.
    let mut wanted = true;
    for d in block.iter_mut().rev() {
        d.flags_wanted = wanted;
        wanted = d.shape.shows_flags() || d.shape.reads_flags || wanted && d.shape.flags != Effect::Full;
    }
    unknown
}

/// A block being translated.
struct Gen<'a> {
    host: HostCpu,
    asm: Asm<'a>,
    exits: &'a mut Vec<Exit>,
    points: &'a mut Vec<Point>,
    counts: &'a mut Counts,
    key: &'a Key,
    /// Where the guest's flags are.
    flags: Flags,
    /// The offset of the guest instruction being translated.
    guest: u16,
    /// Its last check used the entry kept for the stack.
    kept: bool,
    /// The guest's mode by now: the block's own until a `stac` or `clac`.
    mode: CodeMode,
    /// `CpuState::blocked` may say that the instruction being translated is the one after an `sti`.
    held: bool,
    /// The block has called [`area::stub::X87`].
    x87: bool,
    /// The block has had an `lfence` or `mfence`.
    fenced: bool,
    /// TEMPORARY. How far rsp is from where it was, and the accesses that a check can still be shared with.
    moved: i32,
    seen: Vec<Seen>,
    cold: Vec<OutOfLine>,
}

/// TEMPORARY.
struct Seen {
    base: u8,
    at: i32,
    write: bool,
    used: bool,
}

impl Gen<'_> {
    /// TEMPORARY. Drops the accesses whose base the instruction changed, except where rsp moved by a known distance.
    fn forget(&mut self, d: &Decoded) {
        let mut writes = d.shape.writes(&d.raw);
        let o = d.raw.opcode;
        if matches!(d.shape.kind, Kind::Access(_)) {
            self.seen.clear();
        }
        let steps = matches!(d.shape.kind, Kind::Push(_) | Kind::Pop | Kind::PopTo | Kind::PushFlags | Kind::PopFlags);
        if steps && !(d.shape.kind == Kind::Pop && d.shape.rm == regs::RSP) {
            writes &= !(1 << regs::RSP);
        } else if writes & 1 << regs::RSP != 0 {
            // add or sub rsp, constant
            let digit = d.raw.modrm >> 3 & 7;
            if o.map == 0 && o.w && matches!(o.byte, 0x81 | 0x83) && d.raw.modrm >= 0xc0 && matches!(digit, 0 | 5) {
                let by = d.raw.value(d.shape.imm) as i32;
                self.moved = self.moved.wrapping_add(if digit == 0 { by } else { by.wrapping_neg() });
                writes &= !(1 << regs::RSP);
            }
        }
        self.seen.retain(|s| writes & 1 << s.base == 0);
    }

    /// Counts the block's runs, in its own word.
    fn count_runs(&mut self) -> Option<u32> {
        let (n, at) = size::block()?;
        let was = self.asm.turn(size::Part::Counting);
        self.asm.constant(regs::SCRATCH2, at);
        let word = emit::Rm::at(regs::SCRATCH2, 0);
        self.asm.load(regs::SCRATCH, word, 8);
        self.asm.lea(regs::SCRATCH, emit::Address { base: Some(regs::SCRATCH), index: None, disp: 1 }, 8);
        self.asm.store(word, regs::SCRATCH);
        self.asm.turn(was);
        Some(n)
    }

    fn describe(&self, n: u32, block: &[Decoded], stood: &Counts, cold_at: u32, outer_at: u32) {
        let mut w = [0; size::WORDS];
        w[..size::PARTS].copy_from_slice(&self.asm.bill);
        let c = &self.counts;
        let more = [
            self.asm.here(),
            self.guest.into(),
            block.len() as u32,
            self.key.mode.0 | if self.asm.shared { CodeMode::SHARED } else { 0 },
            self.key.frame as u32 | (self.key.pc % emu_x86math::PAGE) as u32,
            self.exits.len() as u32,
            self.points.len() as u32,
            (c.table - stood.table) as u32,
            (c.fixed - stood.fixed) as u32,
            (c.stack - stood.stack) as u32,
            count::shared(block) as u32,
            cold_at,
            outer_at,
            (c.saved - stood.saved) as u32,
            (c.table_covered - stood.table_covered) as u32,
            (c.table_covered_ahead - stood.table_covered_ahead) as u32,
            (c.table_groups - stood.table_groups) as u32,
            (c.stack_covered - stood.stack_covered) as u32,
            (c.stack_covered_ahead - stood.stack_covered_ahead) as u32,
            (c.stack_groups - stood.stack_groups) as u32,
            (c.restored - stood.restored) as u32,
            (c.recomputed - stood.recomputed) as u32,
        ];
        w[size::PARTS..].copy_from_slice(&more);
        size::describe(n, &w);
    }

    /// From here on, a fault belongs to this guest instruction, with the flags where they are now.
    fn point(&mut self) {
        let flags = self.flags.record();
        debug_assert!(flags.is_some(), "a point without a record of the flags");
        if flags == Some(FlagsAt::Host) {
            flags::needed(&self.asm);
        }
        self.points.push(Point { host: self.asm.here(), guest: self.guest, flags: flags.unwrap_or(FlagsAt::Host) });
    }
}

/// Offsets in a vCPU's area that generated code uses, and the words it passes there. The crate's
/// description has the rules.
///
/// Everything before [`USER`](area::USER) is mapped again in front of each process's part, so these offsets
/// hold in every view.
pub mod area {
    /// The [`emu_x86cpu::CpuState`]; [`emu_x86cpu::offset`] has its fields.
    pub const STATE: usize = 0;
    /// The 32-bit word a poll reads: not 0 when somebody wants the vCPU. Nothing else is in its two cache lines, which other
    /// threads take away by writing to it: CPUs fetch lines by the pair (Intel's optimization manual, "spatial prefetcher").
    pub const REQUEST: usize = 0x400;
    /// 16 bits: the flags as `lahf` and `seto al` leave them in AX.
    pub const SAVED_FLAGS: usize = 0x808;
    /// Six words of 8 bytes for the generator's own use inside a block.
    pub const SPILL: usize = 0x810;
    pub const SPILL_WORDS: usize = 6;
    /// The kept TLB entry for the stack: the kernel's and the user's. The tag is at 0 and the host
    /// page at 16.
    pub const STACK_ENTRY: [usize; 2] = [0x840, 0x860];
    /// The tag of a kept entry that holds nothing.
    pub const KEPT_EMPTY: u64 = 1 << 63;

    /// Where the stubs' addresses are.
    pub mod stub {
        /// A TLB check failed.
        pub const MISS: usize = 0x880;
        /// [`super::REQUEST`] isn't 0.
        pub const POLL: usize = 0x888;
        /// The instruction at the point is for the interpreter. [`LEAVE`] says the same without a point, which takes time to look up.
        pub const INTERPRET: usize = 0x890;
        /// An exit that isn't linked.
        pub const EXIT: usize = 0x898;
        /// A jump to an address in r11.
        pub const INDIRECT: usize = 0x8a0;
        /// The guest's x87 registers have to be in the CPU.
        pub const X87: usize = 0x8b0;
        /// A guest's `syscall`, and its `sysretq`.
        pub const SYSCALL: usize = 0x8b8;
        pub const SYSRET: usize = 0x8c0;
        /// `rep movs` and `rep stos`.
        pub const STRING: usize = 0x8e0;
        /// The instruction at the address in r11 is for the interpreter.
        pub const LEAVE: usize = 0x8e8;
        /// `repe cmps` and `repne scas`.
        pub const COMPARE: usize = 0x8f0;
        /// A shared block asks for one of its own address, which is in r11.
        pub const OWN: usize = 0x8f8;
    }

    /// A 64-bit word each: the `CodeMode` that `syscall` and `sysretq` lead to, or 0.
    pub const SYSCALL_MODE: usize = 0x8c8;
    pub const SYSRET_MODE: usize = 0x8d0;
    /// The flags that only the interpreter turns on: TF for a single step, AC for another mode, and IF while an interrupt
    /// waits for that.
    pub const HELD_FLAGS: usize = 0x8d8;

    /// The host address of the code cache's first byte. A jump cache entry's host offset counts from it.
    pub const CODE_BASE: usize = 0x8a8;
    /// From here to the kernel's TLB is the runtime's own.
    pub const RUNTIME: usize = 0x900;

    /// The page that the shared block the vCPU is in is at, or was last.
    pub const PAGE_BASE: usize = 0xff0;
    /// How many more runs of shared blocks until one asks for its own. 4 bytes.
    pub const SHARED_LEFT: usize = 0xff8;

    /// The counts of blocks that count, 8 bytes each: [`super::Tally`].
    pub const TALLY: usize = 0xe80;

    /// 512 TLB entries of 32 bytes.
    pub const KERNEL_TLB: usize = 0x1000;
    /// The 32-bit numbers of the pages that hold code, [`PAGES`] of them: [`page_offset`].
    pub const KERNEL_PAGES: usize = 0x5000;
    /// The jump cache, [`JUMPS`] entries of 16 bytes: the guest address, then the low 32 bits
    /// [`emu_x86cpu::CodeMode`] and the high 32 the host offset from [`CODE_BASE`]. [`jump_offset`]
    /// says which entry an address has.
    pub const KERNEL_JUMPS: usize = 0x9000;
    /// The current process's part, which has the same three tables. What comes before it is mapped again
    /// in front of every process's.
    pub const USER: usize = 0x1_9000;
    pub const USER_TLB: usize = USER;
    pub const USER_PAGES: usize = USER + 0x4000;
    pub const USER_JUMPS: usize = USER + 0x8000;
    /// The TLB of kernel code that may touch user pages ([`emu_x86cpu::CodeMode::USER_PAGES`]), as large as the others. It has pages of both
    /// kinds, so no other code may look in it.
    pub const BOTH_TLB: usize = USER + 0x1_8000;
    pub const LEN: usize = USER + 0x1_c000;

    /// How many page numbers each table has, and how many jumps each jump cache.
    pub const PAGES: usize = 4096;
    pub const JUMPS: usize = 4096;

    /// How many entries each TLB has.
    pub const TLB_ENTRIES: u32 = 512;

    /// Bits 15:0 of the word [`stub::MISS`] takes in r11d: the access's size in bytes.
    pub const ACCESS_SIZE: u32 = 0xffff;
    /// A write, or the read of a read-modify-write.
    pub const ACCESS_WRITE: u32 = 1 << 16;
    /// The access may use supervisor pages: code of CPL 0 to 2.
    pub const ACCESS_KERNEL: u32 = 1 << 17;
    /// The access may use user pages: code of CPL 3, or kernel code with `CodeMode::USER_PAGES`.
    pub const ACCESS_USER: u32 = 1 << 18;
    /// Keep the page for the stack.
    pub const ACCESS_KEPT: u32 = 1 << 19;
    /// For [`stub::STRING`] and [`stub::COMPARE`]: there are elements at rsi, and rax isn't one.
    pub const ACCESS_MOVES: u32 = 1 << 20;

    /// The word [`stub::MISS`] takes in r11d for an access of `size` bytes, 1 to 4096, by code of `mode`.
    /// `kept` asks for the page to be kept for the stack.
    pub const fn access(mode: emu_x86cpu::CodeMode, size: u32, write: bool, kept: bool) -> u32 {
        let pages = if mode.cpl() == 3 {
            ACCESS_USER
        } else if mode.has(emu_x86cpu::CodeMode::USER_PAGES) {
            ACCESS_KERNEL | ACCESS_USER
        } else {
            ACCESS_KERNEL
        };
        size & ACCESS_SIZE | pages | if write { ACCESS_WRITE } else { 0 } | if kept { ACCESS_KEPT } else { 0 }
    }

    /// Where the number of the page `va` is in is, from [`KERNEL_PAGES`] or, for CPL 3, [`USER_PAGES`].
    pub const fn page_offset(va: u64) -> usize {
        (va >> 12) as usize % PAGES * 4
    }

    /// Where `va`'s entry is, from [`KERNEL_JUMPS`] or, for CPL 3, [`USER_JUMPS`]. What a page's addresses have in common changes the same
    /// bits in each, so that they have [`JUMPS_IN_PAGE`] entries between them.
    pub const fn jump_offset(va: u64) -> usize {
        (va ^ va >> 12) as usize & (JUMPS - 1) << 4
    }

    /// The addresses of a page are 16 bytes apart in as many entries.
    pub const JUMPS_IN_PAGE: usize = 256;
}

#[cfg(test)]
mod tests;
