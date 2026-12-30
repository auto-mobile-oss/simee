//! The code generator of simee's own CPU translator (#4827, docs/design/x86-translator.md sections 1
//! to 3 and 8): a block of guest code in, x86-64 host bytes out, with what the cache needs to link the
//! block and the runtime to find the guest instruction behind a fault. It emits bytes and runs none, so
//! it builds and is tested on every host.
//!
//! [`generate`] translates 64-bit code: integer, SSE, MMX and x87 instructions. A block ends before an instruction it
//! doesn't know, through [`area::stub::LEAVE`].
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
//! | [`EXIT`](area::stub::EXIT) | `call` | the exit's number, and [`ALONE_EXIT`] | guest address to go to | never |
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
//! - **One check may stand for several accesses** of a block, all off one register and in one page. The first checks for all, and puts
//!   the host's address less the guest's in the area, at [`area::GROUP`] or beside the kept entry's page. The others take it from there,
//!   each at its own instruction. It stays there over calls of stubs, so what takes the page's entry away puts [`area::NOWHERE`] in
//!   its place, and an access that comes later faults on the host.
//! - A group's check that fails calls `MISS` for the first access alone and is made again. If that fails too, the block leaves through an exit of
//!   kind [`ExitKind::Alone`], to the block for the same place whose [`Key::mode`] has [`CodeMode::ALONE`]: there each access has its own check.
//!   That block has no [`Unit::outer`]: only its own page leads to it.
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
//!   entry, at each that an earlier one has checked for, and at each host instruction that can raise #DE, #XM, #MF or a misaligned operand's #GP.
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
mod moved;
mod regs;
mod vector;

pub use count::Tally;
pub use emu_x86math::{FlagsAt, Point, Term};
pub use flags::Counts;
pub use moved::{Moves, Spot, What, move_to, moved};

use std::cell::Cell;

use alu::{Decoded, Effect, Kind, Raw, Shape};
use emit::Asm;
use emu_x86cpu::{CodeMode, CodeSize};
use emu_x86dec::{Fault, MAX_LEN, Mode, Model, Op, Reader, Reg};
use flags::Flags;
use flow::OutOfLine;
use group::Plan;

/// What a block is found by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    /// The linear address of its first instruction.
    pub pc: u64,
    /// The physical page's address.
    pub frame: u64,
    pub mode: CodeMode,
}

/// With the exit's number in r10: one of kind [`ExitKind::Alone`].
pub const ALONE_EXIT: u32 = 1 << 30;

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

/// Declares a struct whose fields only this crate can set, so that a value of it is one that this crate made: the runtime runs what it says
/// without a look. With the feature `forge`, which only tests turn on, the fields are public.
macro_rules! made_here {
    ($(#[$about:meta])* pub struct $name:ident { $($(#[$field_about:meta])* $field:ident: $type:ty,)* }) => {
        #[cfg(not(feature = "forge"))]
        $(#[$about])*
        pub struct $name { $($(#[$field_about])* pub(crate) $field: $type,)* }

        #[cfg(feature = "forge")]
        $(#[$about])*
        pub struct $name { $($(#[$field_about])* pub $field: $type,)* }
    };
}
pub(crate) use made_here;

made_here! {
/// A block's host code, before it has an address. Only [`generate`] and its like fill one.
#[derive(Clone, Debug, Default)]
pub struct Unit {
    code: Vec<u8>,
    /// Bytes of guest code it came from, from [`Key::pc`] on.
    source_len: u16,
    exits: Vec<Exit>,
    /// In order of `host`: from here on, a fault belongs to this guest instruction.
    points: Vec<Point>,
    /// Where links from another page arrive, an offset in `code`: it compares the number of the block's own page
    /// with the vCPU's current one, and goes on to the block's start. `None`: only its own page links to it.
    outer: Option<u32>,
}
}

impl Unit {
    pub fn code(&self) -> &[u8] {
        &self.code
    }

    /// Bytes of guest code it came from, from [`Key::pc`] on.
    pub fn source_len(&self) -> u16 {
        self.source_len
    }

    pub fn exits(&self) -> &[Exit] {
        &self.exits
    }

    /// In order of `host`.
    pub fn points(&self) -> &[Point] {
        &self.points
    }

    /// Where links from another page arrive, an offset in the code.
    pub fn outer(&self) -> Option<u32> {
        self.outer
    }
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
    /// To the block for the same place without groups: the one whose [`Key::mode`] has [`CodeMode::ALONE`].
    Alone,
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
///
/// So it is for these two pages alone, and `moves`, which is what an earlier block left there, says that this one can't be moved.
#[allow(clippy::too_many_arguments)]
pub fn generate_across(
    host: HostCpu,
    model: &Model,
    key: &Key,
    page: Option<u32>,
    source: &[u8],
    beyond: Beyond<'_>,
    out: &mut Unit,
    moves: &mut Moves,
) -> Result<(), Interpret> {
    moves.pin();
    generate_any(host, model, key, page, source, Some(beyond), out, &mut Counts::default(), None)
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
    generate_any(host, model, key, page, source, None, out, counts, None)
}

/// [`generate`], listing in `moves` what [`moved()`] has to know to copy the block to another address.
pub fn generate_movable(
    host: HostCpu,
    model: &Model,
    key: &Key,
    page: Option<u32>,
    source: &[u8],
    out: &mut Unit,
    moves: &mut Moves,
) -> Result<(), Interpret> {
    generate_any(host, model, key, page, source, None, out, &mut Counts::default(), Some(moves))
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
    mut moves: Option<&mut Moves>,
) -> Result<(), Interpret> {
    let alone = key.mode.has(CodeMode::ALONE);
    let key = &Key { mode: key.mode.own(), ..*key };
    let compat = key.mode.size() == CodeSize::Bits32;
    if !translates(key) {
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
    let Kept { block, cold, mut plan } = kept;
    plan.clear();
    // Groups are for 64-bit code alone: their covered accesses add in 64 bits.
    if !alone && beyond.is_none() && !compat {
        plan.make(&block);
    }
    if block.is_empty() || beyond.is_some() && block[0].insn.len() <= source.len() {
        KEPT.set(Kept { block, cold, plan });
        return Err(Interpret);
    }
    out.code.clear();
    out.exits.clear();
    out.points.clear();
    if let Some(m) = &mut moves {
        m.begin(model, key, page, &block, unknown, source);
    }
    counts.blocks += 1;
    counts.instructions += block.len() as u64;
    let mut g = Gen {
        host,
        asm: Asm { code: &mut out.code, moves: moves.filter(|m| !m.pinned), compat },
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
        cold,
        plan,
    };
    g.tally_block(&block);
    g.plan.count(g.counts);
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
    let outer = page.filter(|_| !alone).map(|number| g.outer(number));
    g.finish();
    g.cold.clear();
    KEPT.set(Kept { block, cold: g.cold, plan: g.plan });
    out.outer = outer;
    Ok(())
}

/// Room for a block's parts, which the next one uses again.
#[derive(Default)]
struct Kept {
    block: Vec<Decoded>,
    cold: Vec<OutOfLine>,
    plan: Plan,
}

thread_local! {
    static KEPT: Cell<Kept> = const { Cell::new(Kept { block: Vec::new(), cold: Vec::new(), plan: Plan::NONE }) };
}

/// The last 64 KiB below 4 GiB are never a program's, and from there a 32-bit address would wrap.
const COMPAT_END: u64 = 0xffff_0000;

/// Whether there are blocks for this key's mode: 64-bit code, and a program's 32-bit code with flat segments (#6113).
fn translates(key: &Key) -> bool {
    !key.mode.has(CodeMode::ALIGN)
        && match key.mode.size() {
            CodeSize::Bits64 => true,
            CodeSize::Bits32 => key.mode.cpl() == 3 && key.mode.has(CodeMode::FLAT) && key.pc < COMPAT_END,
            CodeSize::Bits16 => false,
        }
}

fn mode_of(key: &Key) -> Mode {
    if key.mode.size() == CodeSize::Bits32 { Mode::Bits32 } else { Mode::Bits64 }
}

/// Whether the last `left` bytes of `source`, which no instruction is in, begin one that goes on in the next page.
#[cold]
fn goes_on(model: &Model, key: &Key, source: &[u8], left: usize) -> bool {
    let end = key.pc.wrapping_add(source.len() as u64);
    let last = &source[source.len() - left..];
    end.is_multiple_of(emu_x86math::PAGE)
        && left < MAX_LEN
        && matches!(emu_x86dec::decode(model, mode_of(key), last, end.wrapping_sub(left as u64)), Err(Fault::NeedMore))
}

/// Leaves the block's instructions in `block`, `most` at the most, and says whether it ends before one that is the interpreter's. One that
/// goes on in the next page has a block of its own.
fn decode(host: HostCpu, model: &Model, key: &Key, source: &[u8], most: usize, block: &mut Vec<Decoded>) -> bool {
    block.clear();
    let mut left = source.len();
    let mut reader = Reader::of(model, mode_of(key), source, key.pc);
    let compat = key.mode.size() == CodeSize::Bits32;
    let mut unknown = false;
    while left > 0 && block.len() < most {
        unknown = true;
        let Some(insn) = reader.next() else {
            unknown = !goes_on(model, key, source, left);
            break;
        };
        let raw = Raw::of(&insn, compat);
        let shape = if vector::is_one(&insn, &raw) { vector::shape(key.mode, &insn, &raw) } else { Shape::new(&insn, &raw) };
        let Some(shape) = shape else { break };
        // A store through CS is #GP in 32-bit code, whose segments count (SDM 3A 5.5): the interpreter raises it.
        if compat && shape.memory.is_some_and(|(_, access)| access.write) && insn.mem().is_some_and(|m| m.seg == Reg::CS) {
            break;
        }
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
    cold: Vec<OutOfLine>,
    /// Which accesses one check stands for.
    plan: Plan,
}

impl Gen<'_> {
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
    /// The current process's part: a TLB, page numbers and a jump cache. It comes first, where an instruction names the fields of the first entry of
    /// its TLB in one byte: what programs do most is look there. What comes behind it is mapped again behind every process's.
    pub const USER: usize = 0;
    /// 512 TLB entries of 32 bytes.
    pub const USER_TLB: usize = USER;
    /// The 32-bit numbers of the pages that hold code, [`PAGES`] of them: [`page_offset`].
    pub const USER_PAGES: usize = USER + 0x4000;
    /// The jump cache, [`JUMPS`] entries of 16 bytes: the guest address, then the low 32 bits
    /// [`emu_x86cpu::CodeMode`] and the high 32 the host offset from [`CODE_BASE`]. [`jump_offset`]
    /// says which entry an address has first. If that is another's, it may have any of the four in the same 64 bytes, or of the four in the
    /// line that [`jump_other`] leads to.
    pub const USER_JUMPS: usize = USER + 0x8000;
    /// The TLB of kernel code that may touch user pages ([`emu_x86cpu::CodeMode::USER_PAGES`]), as large as the others. It has pages of both
    /// kinds, so no other code may look in it.
    pub const BOTH_TLB: usize = USER + 0x1_8000;

    /// What all processes share, up to [`LEN`].
    pub const SHARED: usize = USER + 0x1_c000;
    /// The [`emu_x86cpu::CpuState`]; [`emu_x86cpu::offset`] has its fields.
    pub const STATE: usize = SHARED;
    /// The 32-bit word a poll reads: not 0 when somebody wants the vCPU. Nothing else is in its two cache lines, which other
    /// threads take away by writing to it: CPUs fetch lines by the pair (Intel's optimization manual, "spatial prefetcher").
    pub const REQUEST: usize = SHARED + 0x400;
    /// 16 bits: the flags as `lahf` and `seto al` leave them in AX.
    pub const SAVED_FLAGS: usize = SHARED + 0x808;
    /// Two words of 8 bytes for the generator's own use inside a block.
    pub const SPILL: usize = SHARED + 0x810;
    pub const SPILL_WORDS: usize = 2;
    /// The host's address less the guest's, for the accesses that an earlier one of their block has checked for: a word for each of up to
    /// [`GROUPS`] registers at a time. The block fills one before it reads it. The runtime puts [`NOWHERE`] there when the page's entry goes.
    pub const GROUP: usize = SHARED + 0x820;
    pub const GROUPS: usize = 4;
    /// Added to any canonical address this gives one that isn't, so that the access faults on the host.
    pub const NOWHERE: u64 = 1 << 62;
    /// The kept TLB entry for the stack: the kernel's and the user's. The tag is at 0, the host
    /// page at 16, and at 24 what [`GROUP`] is for the others.
    pub const STACK_ENTRY: [usize; 2] = [SHARED + 0x840, SHARED + 0x860];
    /// The tag of a kept entry that holds nothing.
    pub const KEPT_EMPTY: u64 = 1 << 63;

    /// Where the stubs' addresses are.
    pub mod stub {
        use super::SHARED;

        /// A TLB check failed.
        pub const MISS: usize = SHARED + 0x880;
        /// [`super::REQUEST`] isn't 0.
        pub const POLL: usize = SHARED + 0x888;
        /// The instruction at the point is for the interpreter. [`LEAVE`] says the same without a point, which takes time to look up.
        pub const INTERPRET: usize = SHARED + 0x890;
        /// An exit that isn't linked.
        pub const EXIT: usize = SHARED + 0x898;
        /// A jump to an address in r11.
        pub const INDIRECT: usize = SHARED + 0x8a0;
        /// The guest's x87 registers have to be in the CPU.
        pub const X87: usize = SHARED + 0x8b0;
        /// A guest's `syscall`, and its `sysretq`.
        pub const SYSCALL: usize = SHARED + 0x8b8;
        pub const SYSRET: usize = SHARED + 0x8c0;
        /// `rep movs` and `rep stos`.
        pub const STRING: usize = SHARED + 0x8e0;
        /// The instruction at the address in r11 is for the interpreter.
        pub const LEAVE: usize = SHARED + 0x8e8;
        /// `repe cmps` and `repne scas`.
        pub const COMPARE: usize = SHARED + 0x8f0;
    }

    /// A 64-bit word each: the `CodeMode` that `syscall` and `sysretq` lead to, or 0.
    pub const SYSCALL_MODE: usize = SHARED + 0x8c8;
    pub const SYSRET_MODE: usize = SHARED + 0x8d0;
    /// The flags that only the interpreter turns on: TF for a single step, AC for another mode, and IF while an interrupt
    /// waits for that.
    pub const HELD_FLAGS: usize = SHARED + 0x8d8;

    /// The host address of the code cache's first byte. A jump cache entry's host offset counts from it.
    pub const CODE_BASE: usize = SHARED + 0x8a8;
    /// From here to the kernel's TLB is the runtime's own.
    pub const RUNTIME: usize = SHARED + 0x900;

    /// The counts of blocks that count, 8 bytes each: [`super::Tally`].
    pub const TALLY: usize = SHARED + 0xe80;

    /// The kernel's tables, the same three.
    pub const KERNEL_TLB: usize = SHARED + 0x1000;
    pub const KERNEL_PAGES: usize = SHARED + 0x5000;
    pub const KERNEL_JUMPS: usize = SHARED + 0x9000;
    pub const LEN: usize = SHARED + 0x1_9000;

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

    /// Where `va`'s entry is first, from [`KERNEL_JUMPS`] or, for CPL 3, [`USER_JUMPS`]. What a page's addresses have in common changes the same
    /// bits in each, so that they have [`JUMPS_IN_PAGE`] entries between them.
    pub const fn jump_offset(va: u64) -> usize {
        (va ^ va >> 12) as usize & (JUMPS - 1) << 4
    }

    /// Changed in [`jump_offset`], these bits give `va`'s other line, and changed there the first one again. The 64 addresses that have
    /// their first place in one line have 32 other ones between them, all of the same page's.
    pub const fn jump_other(va: u64) -> usize {
        (va as usize & 63 | 1) << 6
    }

    /// The addresses of a page are 16 bytes apart in as many entries.
    pub const JUMPS_IN_PAGE: usize = 256;
}

#[cfg(test)]
mod tests;
