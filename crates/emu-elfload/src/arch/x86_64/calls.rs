//! Variable arguments, as the System V x86-64 convention has them, which Android's x86-64 and this host's share: a
//! function that takes `...` gets its first six whole arguments in registers, its first eight floating ones in vector
//! registers, and the rest on the stack, and a `va_list` is a structure that says where each next one is.

use std::arch::naked_asm;

use crate::calls::kinds;
use crate::thunk::{self, Moved};

/// The size of the area that [`Registers`] begin with, the six general registers: `gp_offset` counts in it.
const GENERAL: u32 = 48;
/// The end of the vector registers' part, where `fp_offset` stops.
const VECTORS: u32 = GENERAL + 8 * 16;

/// A `va_list`: `__va_list_tag` of the System V convention.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Arguments {
    /// How far into the area the next whole argument is, or `GENERAL` and more once the six are taken.
    pub gp_offset: u32,
    /// The same for the next floating one, from `GENERAL` to `VECTORS`.
    pub fp_offset: u32,
    pub overflow_arg_area: *const u8,
    pub reg_save_area: *const u8,
}

impl Arguments {
    /// # Safety
    /// The call that these are the arguments of has another one, a whole number or a pointer.
    pub unsafe fn whole(&mut self) -> u64 {
        // SAFETY: the caller's word that there is one, and the convention's for where.
        unsafe {
            if self.gp_offset < GENERAL {
                let from = self.reg_save_area.add(self.gp_offset as usize);
                self.gp_offset += 8;
                return from.cast::<u64>().read();
            }
            self.stack(8).cast::<u64>().read()
        }
    }

    /// # Safety
    /// The call that these are the arguments of has another one, a `double`.
    pub unsafe fn double(&mut self) -> f64 {
        // SAFETY: as above.
        f64::from_bits(unsafe { self.floating(8).cast::<u64>().read() })
    }

    /// # Safety
    /// The call that these are the arguments of has another one, a `long double`: Android's is IEEE binary128, which this
    /// convention passes in one vector register, or on the stack aligned to 16.
    pub unsafe fn quad(&mut self) -> u128 {
        // SAFETY: as above.
        unsafe { self.floating(16).cast::<u128>().read() }
    }

    /// Where the next floating argument of `size` bytes is: a vector register's slot, or the stack.
    unsafe fn floating(&mut self, size: usize) -> *const u8 {
        if self.fp_offset < VECTORS {
            // SAFETY: the register save area, which has the slots of eight vector registers.
            let from = unsafe { self.reg_save_area.add(self.fp_offset as usize) };
            self.fp_offset += 16;
            return from;
        }
        // SAFETY: the caller's word that there is one more.
        unsafe { self.stack(size) }
    }

    /// The next `size` bytes of the stack, aligned to their size: 8 or 16.
    unsafe fn stack(&mut self, size: usize) -> *const u8 {
        let from = if size == 16 { self.overflow_arg_area.map_addr(|a| (a + 15) & !15) } else { self.overflow_arg_area };
        // SAFETY: inside the caller's arguments, which the caller says go on.
        self.overflow_arg_area = unsafe { from.add(size) };
        from
    }
}

/// What a call brought in registers. A handler puts its answer in both results: the function's type says which one the
/// caller reads.
#[repr(C, align(16))]
#[derive(Debug)]
pub struct Registers {
    general: [u64; 6],
    vectors: [u128; 8],
    result: u64,
    real: u64,
}

/// How many whole arguments (or pointers) and floating ones a call brings in registers.
pub const WHOLE: usize = 6;
pub const REAL: usize = 8;

/// The arguments of a native method that are on the stack: the whole ones past the six registers, counting the environment
/// and the class or the object (which a critical one doesn't get), and the floating ones past the eight. The convention
/// is the same on Android's x86-64 and on this host's, and each takes eight bytes there, in the order they come.
pub fn on_stack(signature: &[u8], critical: bool) -> Option<Vec<Moved>> {
    let (mut whole, mut real) = (if critical { 0 } else { 2 }, 0);
    let mut moved = Vec::new();
    for (kind, _) in kinds(signature)? {
        let (taken, registers) = if matches!(kind, b'F' | b'D') { (&mut real, REAL) } else { (&mut whole, WHOLE) };
        *taken += 1;
        if *taken > registers {
            moved.push(Moved { kind, at: moved.len() as u32 });
        }
    }
    Some(moved)
}

/// An argument that [`on_stack`] says is at `stack`, widened: it is in the low bytes of its eight, and the rest are not its.
///
/// # Safety
/// `stack` is where the native method's arguments past its registers begin, and `moved` is one of those that `on_stack` made.
pub unsafe fn stacked(stack: *const u8, moved: &Moved) -> i64 {
    // SAFETY: the caller's word, and eight bytes for each.
    unsafe {
        let at = stack.add(moved.at as usize * 8);
        match moved.kind {
            b'Z' => i64::from(at.read()),
            b'B' => i64::from(at.cast::<i8>().read()),
            b'C' => i64::from(at.cast::<u16>().read_unaligned()),
            b'S' => i64::from(at.cast::<i16>().read_unaligned()),
            b'I' | b'F' => i64::from(at.cast::<i32>().read_unaligned()),
            _ => at.cast::<i64>().read_unaligned(),
        }
    }
}

impl Registers {
    /// The whole number or pointer in register `n` of the six.
    pub fn whole(&self, n: usize) -> u64 {
        self.general[n]
    }

    /// The bits of the `float` in register `n` of the eight.
    pub fn real(&self, n: usize) -> u32 {
        self.vectors[n] as u32
    }

    /// The first `N` arguments, which are whole numbers or pointers.
    pub fn first<const N: usize>(&self) -> [u64; N] {
        std::array::from_fn(|i| self.general[i])
    }

    /// Answers a whole number or a pointer.
    pub fn answer(&mut self, value: i64) {
        self.result = value as u64;
    }

    /// Answers a `float` or a `double`, by its bits.
    pub fn answer_real(&mut self, bits: u64) {
        self.real = bits;
    }

    /// The arguments after the first `fixed`, which are whole numbers or pointers.
    pub fn after(&self, stack: *const u8, fixed: usize) -> Arguments {
        Arguments {
            gp_offset: 8 * fixed as u32,
            fp_offset: GENERAL,
            overflow_arg_area: stack,
            reg_save_area: std::ptr::from_ref(self).cast(),
        }
    }
}

const _: () = {
    assert!(std::mem::size_of::<Registers>() == 192);
    assert!(std::mem::offset_of!(Registers, vectors) == GENERAL as usize);
    assert!(std::mem::offset_of!(Registers, result) == VECTORS as usize);
};

/// Where every function with variable arguments goes: r10 is its handler, an
/// `extern "C" fn(&mut Registers, *const u8, u64)`, and r11 the handler's last argument.
#[unsafe(naked)]
pub extern "C" fn variable() {
    naked_asm!(
        "push rbp",
        "mov rbp, rsp",
        "sub rsp, 192",
        "mov [rsp], rdi",
        "mov [rsp + 8], rsi",
        "mov [rsp + 16], rdx",
        "mov [rsp + 24], rcx",
        "mov [rsp + 32], r8",
        "mov [rsp + 40], r9",
        "movaps [rsp + 48], xmm0",
        "movaps [rsp + 64], xmm1",
        "movaps [rsp + 80], xmm2",
        "movaps [rsp + 96], xmm3",
        "movaps [rsp + 112], xmm4",
        "movaps [rsp + 128], xmm5",
        "movaps [rsp + 144], xmm6",
        "movaps [rsp + 160], xmm7",
        "mov qword ptr [rsp + 176], 0",
        "mov qword ptr [rsp + 184], 0",
        "mov rdi, rsp",
        "lea rsi, [rbp + 16]",
        "mov rdx, r11",
        "call r10",
        "mov rax, [rsp + 176]",
        "movsd xmm0, [rsp + 184]",
        "leave",
        "ret",
    )
}

/// What ART calls in place of a native method's `function`, for the library at `library` and the entry `next` to go on
/// to: the code for it, or none (empty) for a critical one, which gets no environment and so has nothing to swap. A
/// native method's arguments are in the same places on the host as on Android, so no signature is read.
pub fn native_piece(_signature: &[u8], critical: bool, function: u64, library: u64, next: u64) -> Option<Vec<thunk::Unit>> {
    Some(if critical { Vec::new() } else { thunk::native(function, library, next) })
}
