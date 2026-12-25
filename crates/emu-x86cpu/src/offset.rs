//! Where generated code finds each field of [`CpuState`], in bytes. The numbers are checked in the
//! tests: code already generated has them built in.

use core::mem::offset_of;

use crate::{CpuState, Msrs, Segment};

/// The first of 16, 8 bytes apart.
pub const GPR: usize = offset_of!(CpuState, gpr);
pub const RIP: usize = offset_of!(CpuState, rip);
pub const RFLAGS: usize = offset_of!(CpuState, rflags);
/// 16-byte aligned, as `fxsave64` wants it.
pub const FPU: usize = offset_of!(CpuState, fpu);
/// The first of six [`SEGMENT_SIZE`] apart.
pub const SEG: usize = offset_of!(CpuState, seg);
pub const SEGMENT_SIZE: usize = size_of::<Segment>();
/// A segment's base, from its start.
pub const SEGMENT_BASE: usize = offset_of!(Segment, base);
pub const LDT: usize = offset_of!(CpuState, ldt);
pub const TR: usize = offset_of!(CpuState, tr);
pub const GDT: usize = offset_of!(CpuState, gdt);
pub const IDT: usize = offset_of!(CpuState, idt);
pub const CR0: usize = offset_of!(CpuState, cr0);
pub const CR2: usize = offset_of!(CpuState, cr2);
pub const CR3: usize = offset_of!(CpuState, cr3);
pub const CR4: usize = offset_of!(CpuState, cr4);
/// The first of 8, 8 bytes apart.
pub const DR: usize = offset_of!(CpuState, dr);
pub const MSR: usize = offset_of!(CpuState, msr);
pub const TSC_AUX: usize = MSR + offset_of!(Msrs, tsc_aux);
pub const TSC_OFFSET: usize = MSR + offset_of!(Msrs, tsc_offset);
pub const BLOCKED: usize = offset_of!(CpuState, blocked);
pub const ACTIVITY: usize = offset_of!(CpuState, activity);
