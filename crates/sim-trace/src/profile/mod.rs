//! A whole-system profile of an arm64 guest, sampled from the hypervisor (#186): what a sample
//! is, and everything done with samples that needs no guest memory. emu's half (the stage-1 walk,
//! the frame-pointer unwind and the sampler's schedule) is `emu_vmm::profile`; the design is in
//! docs/research/vm-profiler.md.
//!
//! - [`kallsyms`]: the guest kernel's symbols, from `/proc/kallsyms` or a `System.map`.
//! - [`elf`]: a native library's `.symtab` and `.dynsym` functions, and file offsets to its
//!   virtual addresses.
//! - [`symbolize`]: an address as a function in the kernel, a library, JIT code or `[unknown]`.
//! - [`folded`]: samples as folded stacks, a flame graph's input, and the kernel's share.
//! - [`trace`]: samples as a Perfetto trace of `PerfSample` packets.
//! - [`raw`]: the file emu writes: a run's numbers and its samples' raw addresses.
//! - [`files`]: a session's files in the AVD's state directory, and pruning old sessions.

pub mod elf;
pub mod files;
pub mod folded;
pub mod kallsyms;
pub mod raw;
pub mod symbolize;
pub mod trace;

/// What a vCPU was running when it was sampled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Mode {
    /// EL1: the guest kernel.
    Kernel,
    /// EL0: a guest process.
    User,
    /// Halted in WFI: nothing to unwind.
    Idle,
}

impl Mode {
    /// The mode of a guest running at exception level `el` (0 or 1; the guest never runs at EL2).
    pub fn of_el(el: u8) -> Mode {
        if el == 0 { Mode::User } else { Mode::Kernel }
    }
}

/// Why a stack walk ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Stop {
    /// The frame chain ended (a zero frame pointer): the stack is whole.
    End,
    /// The depth limit cut it.
    Depth,
    /// A frame record's address doesn't translate to guest RAM.
    Unmapped,
    /// A frame pointer is misaligned or doesn't move up the stack (a frame-pointer-less function,
    /// or a corrupt chain).
    BadFrame,
    /// Not walked (an idle vCPU).
    NotWalked,
}

/// One sample of one vCPU.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sample {
    /// Nanoseconds on the clock the caller chose (the guest's boot clock, to merge with an
    /// on-device trace).
    pub ts_ns: u64,
    pub vcpu: u32,
    pub mode: Mode,
    /// The PC first, then each caller's return address: leaf first.
    pub pcs: Vec<u64>,
    pub stop: Stop,
}

/// Whether `addr` is in the upper (TTBR1, kernel) half of the address space: bit 55 picks the
/// translation table whatever the top byte holds (tags, pointer authentication codes).
pub fn is_kernel_address(addr: u64) -> bool {
    addr & (1 << 55) != 0
}
