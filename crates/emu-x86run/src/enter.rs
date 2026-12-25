//! Into translated code and out again: the entry, and the stubs a block calls.
//!
//! `emu_x86gen`'s crate description is the contract. A stub that goes out to Rust stores the guest's registers in
//! the area, takes the host's back and returns from the entry; [`Area::run`] then makes the state exact
//! with the block's points and says why.

use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};

use emu_x86cache::Block;
use emu_x86cpu::{offset, rflags};
use emu_x86gen::area;
use emu_x86walk::{Access, By, Operation};

use crate::area::{Area, Resume, own};
use crate::{Blocks, CodeMemory, Left, Memory, fault, flags, second, sys};

/// Which way translated code was left.
pub(crate) mod reason {
    pub const MISS: u32 = 1;
    pub const POLL: u32 = 2;
    pub const INTERPRET: u32 = 3;
    pub const EXIT: u32 = 4;
    /// An indirect jump to an address the jump cache doesn't have.
    pub const INDIRECT: u32 = 5;
    /// The poll of an indirect jump.
    pub const INDIRECT_POLL: u32 = 6;
    /// An exception of the host's CPU.
    pub const FAULT: u32 = 7;
    /// An access through a kept entry that holds nothing.
    pub const KEPT: u32 = 8;
}

unsafe extern "C" {
    fn simee_x86run_enter();
    fn simee_x86run_reenter();
    static simee_x86run_miss: u8;
    static simee_x86run_poll: u8;
    static simee_x86run_interpret: u8;
    static simee_x86run_exit: u8;
    static simee_x86run_indirect: u8;
    static simee_x86run_underflow: u8;
    static simee_x86run_landing: u8;
}

/// The addresses that go in the area, and where.
pub(crate) fn stubs() -> [(usize, usize); 5] {
    [
        (area::stub::MISS, (&raw const simee_x86run_miss).addr()),
        (area::stub::POLL, (&raw const simee_x86run_poll).addr()),
        (area::stub::INTERPRET, (&raw const simee_x86run_interpret).addr()),
        (area::stub::EXIT, (&raw const simee_x86run_exit).addr()),
        (area::stub::INDIRECT, (&raw const simee_x86run_indirect).addr()),
    ]
}

/// What the bottom of the return stack returns to.
pub(crate) fn underflow() -> usize {
    (&raw const simee_x86run_underflow).addr()
}

/// Where the fault handler sends a thread.
pub(crate) fn landing() -> usize {
    (&raw const simee_x86run_landing).addr()
}

// Everything in here addresses the area through GS. The first byte of `STATE` is the area's.
std::arch::global_asm!(
    ".pushsection .text.simee_x86run,\"ax\",@progbits",
    ".p2align 6",
    ".irp name,enter,reenter,miss,poll,interpret,exit,indirect,underflow,landing",
    ".globl simee_x86run_\\name",
    ".hidden simee_x86run_\\name",
    ".endr",
    // extern "C" fn(): GS base is a view of the area. Loads the guest and jumps to ENTER_AT. Returns when a stub
    // leaves, with the registers the ABI has a callee keep (SysV x86-64 3.2.1) as they were, MXCSR included.
    "simee_x86run_enter:",
    "push rbp",
    "push rbx",
    "push r12",
    "push r13",
    "push r14",
    "push r15",
    "stmxcsr gs:[{HOST_MXCSR}]",
    "mov gs:[{HOST_RSP}], rsp",
    // Loading MXCSR is slow, so only one that isn't there already.
    "mov eax, gs:[{HOST_MXCSR}]",
    "cmp eax, gs:[{FPU} + 24]",
    "je 13f",
    "ldmxcsr gs:[{FPU} + 24]",
    "13:",
    ".irp n,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15",
    "movaps xmm\\n, gs:[{FPU} + 160 + 16 * \\n]",
    ".endr",
    "mov rsp, gs:[{RETURN_SP}]",
    "mov rcx, gs:[{GPR} + 8 * 1]",
    "mov rdx, gs:[{GPR} + 8 * 2]",
    "mov rbx, gs:[{GPR} + 8 * 3]",
    "mov r13, gs:[{GPR} + 8 * 4]",
    "mov rbp, gs:[{GPR} + 8 * 5]",
    "mov rsi, gs:[{GPR} + 8 * 6]",
    "mov rdi, gs:[{GPR} + 8 * 7]",
    "mov r8, gs:[{GPR} + 8 * 8]",
    "mov r9, gs:[{GPR} + 8 * 9]",
    "mov r12, gs:[{GPR} + 8 * 12]",
    "mov r14, gs:[{GPR} + 8 * 14]",
    "mov r15, gs:[{GPR} + 8 * 15]",
    "mov r10, gs:[{R10}]",
    "mov r11, gs:[{R11}]",
    // AL is 0 or 1: adding 7fh overflows for 1. SAHF then loads the others and leaves OF.
    "movzx eax, word ptr gs:[{FLAGS}]",
    "add al, 0x7f",
    "sahf",
    "mov rax, gs:[{GPR}]",
    "jmp qword ptr gs:[{ENTER_AT}]",
    // The entry to go on in the miss stub, whose `ret` takes out of the CPU's list of returns what this puts in.
    "simee_x86run_reenter:",
    "call 14f",
    "ud2",
    "14:",
    "lea rsp, [rsp + 8]",
    "jmp simee_x86run_enter",
    // Called by a block whose TLB check failed. r10: the address, r11d: area::access. Finds the page in the
    // second table, copies it to the first and returns the offset in the page in r10 and the host's page in r11.
    ".p2align 6",
    "simee_x86run_miss:",
    "mov gs:[{SAVE}], rax",
    "lahf",
    "seto al",
    "mov gs:[{FLAGS}], ax",
    "mov gs:[{SAVE} + 8], rcx",
    "mov gs:[{SAVE} + 16], rdx",
    "inc qword ptr gs:[{MISSES}]",
    // Does it cross the page's end?
    "mov eax, r10d",
    "and eax, 0xfff",
    "movzx ecx, r11w",
    "add eax, ecx",
    "cmp eax, 0x1000",
    "ja 80f",
    // rax: the tag to look for. rcx: the set, 128 bytes each.
    "mov rax, r10",
    "and rax, -0x1000",
    "or rax, gs:[{SPACE}]",
    "mov ecx, r10d",
    "shr ecx, 5",
    "and ecx, 0x1ff80",
    "test r10, r10",
    "js 21f",
    "xor rcx, gs:[{TURN}]",
    "21:",
    "add rcx, gs:[{SECOND}]",
    "test r11d, {WRITE}",
    "jnz 20f",
    ".irp n,0,1,2,3",
    "mov rdx, [rcx + 32 * \\n]",
    "xor rdx, rax",
    "test rdx, [rcx + 32 * \\n + 24]",
    "jz 3\\n\\()f",
    ".endr",
    "jmp 81f",
    "20:",
    ".irp n,0,1,2,3",
    "mov rdx, [rcx + 32 * \\n + 8]",
    "xor rdx, rax",
    "test rdx, [rcx + 32 * \\n + 24]",
    "jz 3\\n\\()f",
    ".endr",
    "jmp 81f",
    "33:",
    "add rcx, 32",
    "32:",
    "add rcx, 32",
    "31:",
    "add rcx, 32",
    "30:",
    // rdx: the host's page and its flags. May this code use such a page?
    "mov rdx, [rcx + 16]",
    "mov eax, r11d",
    "shr eax, 16",
    "and eax, edx",
    "test al, {KERNEL} | {USER}",
    "jz 81f",
    // rax: the first table's slot. rsi: its read tag. rcx: its write tag, or an empty one: all ones in slot 0, else 0.
    "mov gs:[{SAVE} + 24], rsi",
    "mov rsi, r10",
    "and rsi, -0x1000",
    "mov eax, r10d",
    "shr eax, 7",
    "and eax, {TLB_MASK}",
    "cmp eax, 1",
    "sbb rcx, rcx",
    "test dl, {WRITABLE}",
    "cmovnz rcx, rsi",
    "test dl, {USER}",
    "jz 40f",
    "add eax, {USER_TLB} - {KERNEL_TLB}",
    "40:",
    "mov gs:[rax + {KERNEL_TLB}], rsi",
    "mov gs:[rax + {KERNEL_TLB} + 8], rcx",
    "mov rcx, rdx",
    "and rcx, -0x1000",
    "mov gs:[rax + {KERNEL_TLB} + 16], rcx",
    "test r11d, {KEPT}",
    "jnz 60f",
    "50:",
    "mov r11, rcx",
    "and r10d, 0xfff",
    "mov rsi, gs:[{SAVE} + 24]",
    "mov rdx, gs:[{SAVE} + 16]",
    "mov rcx, gs:[{SAVE} + 8]",
    "mov rax, gs:[{SAVE}]",
    "ret",
    // Keep the page for the stack, if it may be written and is of the code's own kind: a user page that the
    // kernel reached with AC set would stay within its reach after `clac`.
    "60:",
    "test dl, {WRITABLE}",
    "jz 50b",
    "test dl, {USER}",
    "jnz 61f",
    "mov gs:[{STACK_KERNEL}], rsi",
    "mov gs:[{STACK_KERNEL} + 8], rsi",
    "mov gs:[{STACK_KERNEL} + 16], rcx",
    "jmp 50b",
    "61:",
    "test r11d, {ACCESS_KERNEL}",
    "jnz 50b",
    "mov gs:[{STACK_USER}], rsi",
    "mov gs:[{STACK_USER} + 8], rsi",
    "mov gs:[{STACK_USER} + 16], rcx",
    "jmp 50b",
    "80:",
    "mov dword ptr gs:[{REASON}], {INTERPRET}",
    "jmp 82f",
    "81:",
    "mov dword ptr gs:[{REASON}], {MISS}",
    "82:",
    "mov rdx, gs:[{SAVE} + 16]",
    "mov rcx, gs:[{SAVE} + 8]",
    "mov rax, gs:[{SAVE}]",
    "mov gs:[{GPR}], rax",
    "mov gs:[{R10}], r10",
    "mov r10, [rsp]",
    "mov gs:[{SITE}], r10",
    "lea r10, [rip + 83f]",
    "mov [rsp], r10",
    "mov r10, gs:[{R10}]",
    "ret",
    "83:",
    "jmp 95f",
    // Called; never return to the block, but for poll's, through `Area::go`.
    "simee_x86run_poll:",
    "mov dword ptr gs:[{REASON}], {POLL}",
    "jmp 90f",
    "simee_x86run_interpret:",
    "mov dword ptr gs:[{REASON}], {INTERPRET}",
    "jmp 90f",
    "simee_x86run_exit:",
    "mov dword ptr gs:[{REASON}], {EXIT}",
    "90:",
    // The block's call stays in the CPU's own list of returns until a `ret` takes it out: this one does, and is the only one
    // that is guessed wrong. Without it each one after it in Rust would be.
    "mov gs:[{R10}], r10",
    "mov r10, [rsp]",
    "mov gs:[{SITE}], r10",
    "lea r10, [rip + simee_x86run_landing]",
    "mov [rsp], r10",
    "mov r10, gs:[{R10}]",
    "ret",
    // The fault handler's landing: it has stored REASON and SITE.
    "simee_x86run_landing:",
    "mov gs:[{GPR}], rax",
    "lahf",
    "seto al",
    "mov gs:[{FLAGS}], ax",
    // Out: rax and the flags are stored, everything else is the guest's still.
    "95:",
    "mov gs:[{R10}], r10",
    "mov gs:[{R11}], r11",
    "mov gs:[{GPR} + 8 * 1], rcx",
    "mov gs:[{GPR} + 8 * 2], rdx",
    "mov gs:[{GPR} + 8 * 3], rbx",
    "mov gs:[{GPR} + 8 * 4], r13",
    "mov gs:[{GPR} + 8 * 5], rbp",
    "mov gs:[{GPR} + 8 * 6], rsi",
    "mov gs:[{GPR} + 8 * 7], rdi",
    "mov gs:[{GPR} + 8 * 8], r8",
    "mov gs:[{GPR} + 8 * 9], r9",
    "mov gs:[{GPR} + 8 * 12], r12",
    "mov gs:[{GPR} + 8 * 14], r14",
    "mov gs:[{GPR} + 8 * 15], r15",
    ".irp n,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15",
    "movaps gs:[{FPU} + 160 + 16 * \\n], xmm\\n",
    ".endr",
    "stmxcsr gs:[{FPU} + 24]",
    // Bits 5:0 are flags, which a function may leave as it likes (SysV x86-64 3.2.1).
    "mov eax, gs:[{FPU} + 24]",
    "xor eax, gs:[{HOST_MXCSR}]",
    "test eax, 0xffc0",
    "jz 96f",
    "ldmxcsr gs:[{HOST_MXCSR}]",
    "96:",
    "mov gs:[{RETURN_SP}], rsp",
    "mov rsp, gs:[{HOST_RSP}]",
    "pop r15",
    "pop r14",
    "pop r13",
    "pop r12",
    "pop rbx",
    "pop rbp",
    "ret",
    // A `ret` with no call left, r10 and r11 as for the next. Puts rsp back, so that the next one gets here too.
    ".p2align 4",
    "simee_x86run_underflow:",
    "lea rsp, [rsp - 8]",
    // Jumped to. r11: the guest address, r10d: the mode. Keeps every register and the flags.
    "simee_x86run_indirect:",
    "mov gs:[{GPR}], rax",
    "lahf",
    "seto al",
    "mov gs:[{FLAGS}], ax",
    "cmp dword ptr gs:[{REQUEST}], 0",
    "jne 71f",
    "mov gs:[{SAVE} + 8], rcx",
    // rax: area::jump_offset, in the table for the CPL, bits 3:2 of the mode.
    "mov rax, r11",
    "shr rax, 10",
    "xor eax, r11d",
    "and eax, 0x3ff0",
    "mov ecx, r10d",
    "and ecx, 12",
    "cmp ecx, 12",
    "jne 72f",
    "add eax, {USER_JUMPS} - {KERNEL_JUMPS}",
    "72:",
    "mov rcx, gs:[rax + {KERNEL_JUMPS} + 8]",
    "cmp gs:[rax + {KERNEL_JUMPS}], r11",
    "jne 70f",
    "cmp ecx, r10d",
    "jne 70f",
    "shr rcx, 32",
    "add rcx, gs:[{CODE_BASE}]",
    "mov r10, rcx",
    "mov rcx, gs:[{SAVE} + 8]",
    "movzx eax, word ptr gs:[{FLAGS}]",
    "add al, 0x7f",
    "sahf",
    "mov rax, gs:[{GPR}]",
    "jmp r10",
    "70:",
    "mov rcx, gs:[{SAVE} + 8]",
    "mov dword ptr gs:[{REASON}], {INDIRECT}",
    "jmp 95b",
    "71:",
    "mov dword ptr gs:[{REASON}], {INDIRECT_POLL}",
    "jmp 95b",
    ".popsection",
    HOST_MXCSR = const own::HOST_MXCSR,
    HOST_RSP = const own::HOST_RSP,
    RETURN_SP = const own::RETURN_SP,
    REASON = const own::REASON,
    R10 = const own::R10,
    R11 = const own::R11,
    FLAGS = const own::FLAGS,
    SITE = const own::SITE,
    SECOND = const own::SECOND,
    SPACE = const own::SPACE,
    TURN = const own::TURN,
    SAVE = const own::SAVE,
    ENTER_AT = const own::ENTER_AT,
    MISSES = const own::MISSES,
    GPR = const area::STATE + offset::GPR,
    FPU = const area::STATE + offset::FPU,
    REQUEST = const area::REQUEST,
    CODE_BASE = const area::CODE_BASE,
    KERNEL_TLB = const area::KERNEL_TLB,
    USER_TLB = const area::USER_TLB,
    KERNEL_JUMPS = const area::KERNEL_JUMPS,
    USER_JUMPS = const area::USER_JUMPS,
    STACK_KERNEL = const area::STACK_ENTRY[0],
    STACK_USER = const area::STACK_ENTRY[1],
    TLB_MASK = const (area::TLB_ENTRIES - 1) * emu_x86math::ENTRY,
    WRITE = const area::ACCESS_WRITE,
    KEPT = const area::ACCESS_KEPT,
    ACCESS_KERNEL = const area::ACCESS_KERNEL,
    KERNEL = const second::flag::KERNEL,
    USER = const second::flag::USER,
    WRITABLE = const second::flag::WRITABLE,
    MISS = const reason::MISS,
    POLL = const reason::POLL,
    INTERPRET = const reason::INTERPRET,
    EXIT = const reason::EXIT,
    INDIRECT = const reason::INDIRECT,
    INDIRECT_POLL = const reason::INDIRECT_POLL,
);

const _: () = {
    assert!(second::flag::KERNEL == (area::ACCESS_KERNEL >> 16) as u64 && second::flag::USER == (area::ACCESS_USER >> 16) as u64);
    assert!(second::SETS == 1024 && second::WAYS == 4, "the miss stub has these built in");
};

thread_local! {
    /// What this thread's GS base was last set to. Nothing else sets it: on x86-64 Linux it is the program's, and
    /// the C library uses FS.
    static GS: Cell<usize> = const { Cell::new(0) };
}

/// A number for the calling thread that no other ever has. `std::thread::current` counts a reference each time.
fn this_thread() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    thread_local!(static ME: Cell<u64> = const { Cell::new(0) });
    if ME.get() == 0 {
        ME.set(NEXT.fetch_add(1, Ordering::Relaxed));
    }
    ME.get()
}

/// arch_prctl(2)'s operation, which the libc crate doesn't have.
const ARCH_SET_GS: libc::c_long = 0x1001;

/// Points this thread's GS at a view.
pub(crate) fn set_gs(view: *mut u8) {
    static FAST: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if GS.get() == view.addr() {
        return;
    }
    if *FAST.get_or_init(sys::has_fsgsbase) {
        // SAFETY: the kernel says that programs may use the instruction, and nothing else in the process uses GS.
        unsafe { std::arch::asm!("wrgsbase {}", in(reg) view, options(nostack, preserves_flags)) };
    } else {
        // SAFETY: as above, by a system call.
        let r = unsafe { libc::syscall(libc::SYS_arch_prctl, ARCH_SET_GS, view.cast::<c_void>()) };
        assert!(r == 0, "arch_prctl(ARCH_SET_GS): {}", std::io::Error::last_os_error());
    }
    GS.set(view.addr());
}

/// `fxsave` and `fxrstor` ask for an address that is a multiple of 16.
#[repr(C, align(16))]
struct Image([u8; 512]);

/// The FXSAVE image's x87 part: the bytes before MXCSR, and the registers (SDM volume 1, table 10-2).
const X87_HEAD: std::ops::Range<usize> = 0..24;
const X87_REGISTERS: std::ops::Range<usize> = 32..160;

impl Area {
    /// Runs from `at` until generated code needs something. The state is exact when it returns, but for the x87 registers,
    /// which [`Area::state`] fetches.
    ///
    /// Panics when a stub was called or a fault happened where `blocks` has no point: that is a mistake of the generator, and
    /// the guest's state is lost.
    pub fn run(&mut self, code: &CodeMemory, memory: &Memory, blocks: &dyn Blocks, at: Block) -> Left {
        self.resume = None;
        let ax = flags::to_ax(self.registers().rflags);
        self.put(own::FLAGS, ax.into());
        self.obey(memory);
        self.go(code, memory, blocks, code.address(at.entry), simee_x86run_enter)
    }

    /// Goes on after [`Left::Miss`] where the block was: the access is made if [`Area::insert`] has allowed it by now,
    /// and is a miss again if not.
    ///
    /// `None` when there is no such place: the registers were changed ([`Area::registers_mut`]), another PCID selected, or
    /// the code replaced. RIP is exact, so look its block up. The block may have been forgotten, so not after the vCPU left
    /// or polled as far as `emu_x86cache::Grace` is concerned.
    pub fn resume(&mut self, code: &CodeMemory, memory: &Memory, blocks: &dyn Blocks) -> Option<Left> {
        let resume = self.resume.take()?;
        let offset = code.offset(resume.site as usize)?;
        if code.begun(offset) != resume.begun {
            return None;
        }
        self.obey(memory);
        // Through the stub, as if the block had called it again: r10 and r11 are still in the area.
        self.push_return(resume.site);
        Some(self.go(code, memory, blocks, stubs()[0].1, simee_x86run_reenter))
    }

    fn go(&mut self, code: &CodeMemory, memory: &Memory, blocks: &dyn Blocks, mut at: usize, mut enter: unsafe extern "C" fn()) -> Left {
        self.ready(code);
        let mut last = None;
        loop {
            self.put(own::ENTER_AT, at as u64);
            code.entering(&self.pages);
            fault::guarded(&self.here, || {
                // SAFETY: GS base is this area's current view, which `ready` set up for this code; `at` is a block the
                // cache published or one of the stubs. The entry keeps the ABI's registers. Translated code reaches
                // only the area, the return stack and host pages a `HostPage` named, as its generator promises.
                unsafe { enter() }
            });
            enter = simee_x86run_enter;
            code.left(&self.pages);
            match self.get32(own::REASON) {
                reason::POLL if !self.obey(memory) => {
                    // Only the runtime's own business: on, as if nothing had been.
                    at = self.get(own::SITE) as usize;
                }
                reason::MISS if self.filled(blocks, &mut last) => {
                    self.obey(memory);
                    self.push_return(self.get(own::SITE));
                    at = stubs()[0].1;
                    enter = simee_x86run_reenter;
                }
                reason::INDIRECT_POLL if !self.obey(memory) => at = stubs()[4].1,
                why => return self.left(code, blocks, why),
            }
        }
    }

    /// The access that missed: the stub has left the address in r10 and `area::access` in r11.
    fn missed(&self) -> (u64, Access) {
        let word = self.get(own::R11) as u32;
        let kind = if word & area::ACCESS_WRITE != 0 { Operation::Write } else { Operation::Read };
        let by = if word & area::ACCESS_KERNEL != 0 { By::Supervisor } else { By::User };
        (self.get(own::R10), Access { kind, by })
    }

    /// Whether to make the access that missed again. Not when it was the last to be filled too: what was inserted doesn't
    /// allow it, or it goes over the end of a page.
    fn filled(&mut self, blocks: &dyn Blocks, last: &mut Option<(u64, Access)>) -> bool {
        let (va, access) = self.missed();
        last.replace((va, access)) != Some((va, access)) && blocks.fill(self, va, access)
    }

    /// Makes the state exact and says why the block was left.
    fn left(&mut self, code: &CodeMemory, blocks: &dyn Blocks, why: u32) -> Left {
        let site = self.get(own::SITE) as usize;
        let (r10, r11) = (self.get(own::R10), self.get(own::R11));
        let host = self.get_flags(own::FLAGS);
        // Where the host's flags are the guest's, and r11 is where it goes.
        let jump = |area: &mut Area| {
            let s = area.registers_mut();
            s.rip = r11;
            s.rflags = (s.rflags & !rflags::ARITHMETIC) | flags::from_ax(host);
        };
        match why {
            reason::EXIT => {
                jump(self);
                let from = code.offset(site - 1).and_then(|o| blocks.block(o)).map(|id| (id, r10 as u16));
                return Left::NoBlock { from };
            }
            reason::INDIRECT => {
                jump(self);
                return Left::NoBlock { from: None };
            }
            reason::INDIRECT_POLL => {
                jump(self);
                return Left::Request;
            }
            _ => {}
        }
        // A fault names its instruction; a call the one after it.
        let at = if matches!(why, reason::FAULT | reason::KEPT) { site } else { site - 1 };
        let offset = code.offset(at).unwrap_or_else(|| panic!("left translated code from {at:#x}, which isn't any"));
        let (key, point) = blocks.point(offset).unwrap_or_else(|| panic!("no point for the code at {offset:#x} (reason {why})"));
        let saved = self.get_flags(area::SAVED_FLAGS);
        let s = self.registers_mut();
        s.rip = key.pc.wrapping_add(point.guest.into());
        s.rflags = (s.rflags & !rflags::ARITHMETIC) | flags::at(point.flags, host, saved, &s.gpr);
        match why {
            reason::MISS => {
                self.resume = Some(Resume { site: site as u64, begun: code.begun(offset) });
                let (va, access) = self.missed();
                Left::Miss { va, access }
            }
            reason::POLL => Left::Request,
            reason::FAULT => Left::Exception(fault::exception(self.get(own::TRAP), self.registers())),
            _ => Left::Interpret,
        }
    }

    /// What has to be so before translated code runs on this thread.
    fn ready(&mut self, code: &CodeMemory) {
        set_gs(self.base());
        let first = code.range().start;
        if self.code != first {
            self.code = first;
            self.here.code = code.range();
            self.put(area::CODE_BASE, first as u64);
            code.add_vcpu(&self.pages);
        }
        // `ldmxcsr` faults for a bit that doesn't exist.
        let mxcsr = area::STATE + offset::FPU + 24;
        if self.get32(mxcsr) & 0xffff_0000 != 0 {
            let word = self.get(mxcsr);
            self.put(mxcsr, word & !0xffff_0000);
        }
        match self.x87 {
            None => {
                fault::ready_thread();
                self.x87_in();
                self.x87 = Some(this_thread());
            }
            Some(thread) => {
                assert!(thread == this_thread(), "an area that changed threads without `Area::state`");
            }
        }
    }

    /// Loads the guest's x87 registers. They stay in the CPU's while Rust runs: compiled Rust for x86-64 has no use for
    /// them, and the kernel keeps them with the thread.
    fn x87_in(&mut self) {
        let mut image = Image(self.registers().fpu.0);
        let mut host = 0u32;
        // SAFETY: an aligned image, whose MXCSR is replaced by the current one, so that nothing the ABI has a function keep
        // changes. `fxrstor` writes the XMM registers, which are named as lost.
        unsafe {
            std::arch::asm!("stmxcsr [{}]", in(reg) &mut host, options(nostack, preserves_flags));
            image.0[24..28].copy_from_slice(&host.to_le_bytes());
            std::arch::asm!("fxrstor64 [{}]", in(reg) &image, options(nostack, preserves_flags),
                out("xmm0") _, out("xmm1") _, out("xmm2") _, out("xmm3") _, out("xmm4") _, out("xmm5") _, out("xmm6") _, out("xmm7") _,
                out("xmm8") _, out("xmm9") _, out("xmm10") _, out("xmm11") _, out("xmm12") _, out("xmm13") _, out("xmm14") _, out("xmm15") _);
        }
    }

    /// Whether this thread has the guest's x87 registers.
    pub(crate) fn x87_is_here(&self) -> bool {
        self.x87 == Some(this_thread())
    }

    /// Stores the guest's x87 registers in the state, if the CPU has them.
    pub(crate) fn x87_out(&mut self) {
        let Some(thread) = self.x87.take() else { return };
        assert!(thread == this_thread(), "an area that changed threads without `Area::state`");
        let mut image = Image([0; 512]);
        // SAFETY: an aligned image of 512 bytes. Neither raises an x87 exception that is pending. FNINIT gives the thread the
        // x87 state a program starts with (SysV x86-64, 3.2.1 and 3.4.1): no register in use, everything masked.
        unsafe { std::arch::asm!("fxsave64 [{}]", "fninit", in(reg) &mut image, options(nostack, preserves_flags)) };
        let resume = self.resume;
        let to = &mut self.registers_mut().fpu.0;
        let pointers = crate::vector::pointers(to, &image.0);
        to[X87_HEAD].copy_from_slice(&image.0[X87_HEAD]);
        to[6..24].copy_from_slice(&pointers);
        to[X87_REGISTERS].copy_from_slice(&image.0[X87_REGISTERS]);
        self.resume = resume;
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    /// How much of "in and out" is the stubs, in cycles of a chain of adds. The rest is `run` around them.
    #[test]
    #[ignore = "a measurement"]
    fn speed_of_the_bare_entry() {
        let mut area = Area::new().expect("an area");
        let code = CodeMemory::new(1 << 16).expect("code memory");
        // jmp qword ptr gs:[INDIRECT]
        let mut block = [0x65, 0xff, 0x24, 0x25, 0, 0, 0, 0];
        block[4..].copy_from_slice(&(area::stub::INDIRECT as u32).to_le_bytes());
        code.write(0, &block);
        area.ready(&code);
        area.put(own::ENTER_AT, code.address(0) as u64);
        let mut rounds: Vec<f64> = (0..15)
            .map(|_| {
                let start = Instant::now();
                // SAFETY: registers only.
                unsafe { std::arch::asm!("2:", ".rept 100", "add rax, rdx", ".endr", "dec rcx", "jnz 2b", inout("rcx") 10_000u64 => _, out("rax") _, in("rdx") 1u64) };
                let cycle = start.elapsed().as_nanos() as f64 / 1e6;
                let start = Instant::now();
                for _ in 0..100_000 {
                    // SAFETY: as in `go`: `ready` ran, and the block only jumps to a stub, which leaves.
                    unsafe { simee_x86run_enter() };
                }
                start.elapsed().as_nanos() as f64 / 1e5 / cycle
            })
            .collect();
        rounds.sort_by(f64::total_cmp);
        assert_eq!(area.get32(own::REASON), reason::INDIRECT);
        println!("the entry, a jump to a stub and out, without Rust\t{:.1} cycles", rounds[7]);
    }
}
