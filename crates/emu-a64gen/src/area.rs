//! A vCPU's area as generated code sees it. The host's SP holds its address while guest code runs,
//! so what is below it has to be a stack (a signal may be delivered there).

/// X0 to X30, then the guest's current SP: 32 words from the start. A register whose home is a
/// host register is here only between runs.
pub const X: u32 = 0;
/// NZCV as `MRS` gives it.
pub const NZCV: u32 = 256;
/// Where the guest goes on, written by every way out.
pub const PC: u32 = 264;
/// Why the code came out ([`crate::Reason`]).
pub const REASON: u32 = 272;
/// For a miss the address of the access; for a link the code offset of the branch to patch.
pub const DETAIL: u32 = 280;
/// Guest instructions this run may still make.
pub const BUDGET: u32 = 288;
/// The host's SP, for the way out.
pub const HOST_SP: u32 = 296;
/// Where the way in jumps.
pub const CODE: u32 = 304;
/// Not zero: an interrupt waits for PSTATE to allow it.
pub const PENDING: u32 = 312;
/// `DAIF` as `MRS` gives it.
pub const DAIF: u32 = 320;
pub const TPIDR_EL0: u32 = 328;
pub const TPIDRRO_EL0: u32 = 336;
pub const TPIDR_EL1: u32 = 344;
/// `SP_EL0`, while the guest's SP is `SP_EL1`.
pub const SP_EL0: u32 = 352;
/// Whether floating point and SIMD may run, and whose V0 to V31 the host's hold: [`FP_TRAPPED`],
/// [`FP_ALLOWED`] or [`FP_LOADED`].
pub const FP: u32 = 360;
/// The host address of the guest's V0 to V31, 16 bytes each.
pub const V: u32 = 368;
/// The guest's `FPCR` and `FPSR`. While V0 to V31 are loaded the host's `FPCR` holds the same and
/// its `FPSR` is the one that is current.
pub const FPCR: u32 = 376;
pub const FPSR: u32 = 384;
/// The host's `FPCR` and its `d8` to `d15`, which the way in's caller wants back.
pub const HOST_FPCR: u32 = 392;
pub const HOST_D: u32 = 400;
/// For a miss: the host address of the start of the instruction's code, where the runtime may go
/// on once it has filled the TLB, or 0 when it has to find the block at the PC.
pub const RESUME: u32 = 464;
/// For a miss: the budget of the instructions after the missing one, which the head charged and
/// which the runtime gives back when the instruction goes to the interpreter.
pub const REFUND: u32 = 472;

/// `CPACR_EL1.FPEN` traps them here: such an instruction is the interpreter's.
pub const FP_TRAPPED: u64 = 0;
/// They may run, and the guest's registers are not in the host's.
pub const FP_ALLOWED: u64 = 1;
/// The host's registers are the guest's.
pub const FP_LOADED: u64 = 2;

/// The bits of `FPCR` and `FPSR` the CPU offered has; the others read as zero. The interpreter's.
pub const FPCR_WRITABLE: u64 = 0x07c8_0000;
pub const FPSR_WRITABLE: u64 = 0x0800_009f;

/// The views of memory whose rights differ: EL0's (also `LDTR` and `STTR`), EL1's with PSTATE.PAN
/// clear and with it set.
pub const VIEWS: u32 = 3;

/// Entries of a view's jump cache: guest address, then the block's address in the host.
pub const JUMPS: u32 = emu_a64math::JUMPS;
/// The first view's jump cache.
pub const JUMP_CACHE: u32 = 0x1000;

/// Entries of a TLB table: the guest page's address, then what added to a guest address in it
/// gives the host's.
pub const PAGES: u32 = emu_a64math::PAGES;
/// The first view's table for reads; each view has one for reads and then one for writes.
pub const TLB: u32 = JUMP_CACHE + VIEWS * JUMPS * 16;

/// The bytes of the area.
pub const SIZE: u32 = TLB + VIEWS * 2 * PAGES * 16;

/// Where view `view`'s jump cache begins.
pub const fn jump_cache(view: u32) -> u32 {
    JUMP_CACHE + view * JUMPS * 16
}

pub use emu_a64math::{empty_jump, jump_index};

/// Where view `view`'s table for reads or writes begins.
pub const fn tlb(view: u32, write: bool) -> u32 {
    TLB + (view * 2 + write as u32) * PAGES * 16
}

pub use emu_a64math::{empty_page, page_index, passes};
