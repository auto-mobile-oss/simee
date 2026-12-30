//! Where Android and Apple pass arguments differently. Android's variable arguments come in registers first and then
//! on the stack, and a `va_list` is a structure that says where; Apple's are all on the stack. A native method's
//! arguments that don't fit the registers take eight bytes each on Android's stack, and their own size on Apple's.

use std::arch::naked_asm;

use emu_elfmath::packed;

use crate::calls::kinds;
use crate::thunk::{self, Moved};

/// How many whole arguments (or pointers) and floating ones a call brings in registers.
pub const WHOLE: usize = 8;
pub const REAL: usize = 8;

/// An argument that [`on_stack`] says is at `stack`, widened: Apple gives it its own size there.
///
/// # Safety
/// `stack` is where the native method's arguments past its registers begin, and `moved` is one of those that `on_stack` made.
pub unsafe fn stacked(stack: *const u8, moved: &Moved) -> i64 {
    let size = match moved.kind {
        b'Z' | b'B' => 1,
        b'C' | b'S' => 2,
        b'I' | b'F' => 4,
        _ => 8,
    };
    // SAFETY: where `on_stack` says that Apple's convention put it, in its size.
    unsafe {
        let at = stack.add(moved.at as usize * size);
        match size {
            1 => i64::from(at.read()),
            2 => i64::from(at.cast::<i16>().read()),
            4 => i64::from(at.cast::<i32>().read()),
            _ => at.cast::<i64>().read(),
        }
    }
}

/// The arguments of a native method that Apple puts on the stack.
pub fn on_stack(signature: &[u8], critical: bool) -> Option<Vec<Moved>> {
    // The environment and the class or the object, which a critical one doesn't get.
    let (mut general, mut floating) = (if critical { 0 } else { 2 }, 0);
    let (mut end, mut moved) = (0, Vec::new());
    for (kind, size) in kinds(signature)? {
        let taken = if matches!(kind, b'F' | b'D') { &mut floating } else { &mut general };
        *taken += 1;
        if *taken > 8 {
            let at = packed(end, size)?;
            end = (at + 1) * size;
            moved.push(Moved { kind, at: at as u32 });
        }
    }
    Some(moved)
}

/// What ART calls in place of a native method's `function`, for the library at `library` and the entry `next` to go on to:
/// the code for it, none (empty) for a critical one with every argument in a register, or `None` for a signature that
/// isn't well formed.
pub fn native_piece(signature: &[u8], critical: bool, function: u64, library: u64, next: u64) -> Option<Vec<thunk::Unit>> {
    Some(match on_stack(signature, critical)? {
        moved if !moved.is_empty() => thunk::stacked(&moved, function, library, next),
        _ if critical => Vec::new(),
        _ => thunk::native(function, library, next),
    })
}

/// Android's `va_list`, as the arm64 calling convention has it.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Arguments {
    pub stack: *const u8,
    /// The ends of where the registers were saved, and how far before them the next is: 0 when there is none left.
    pub general: *const u8,
    pub floating: *const u8,
    pub general_at: i32,
    pub floating_at: i32,
}

impl Arguments {
    /// # Safety
    /// The call that these are the arguments of has another one, a whole number or a pointer.
    pub unsafe fn whole(&mut self) -> u64 {
        // SAFETY: the caller's word that there is one, and the convention's for where.
        unsafe { self.next(false) }
    }

    /// # Safety
    /// The call that these are the arguments of has another one, a `double`.
    pub unsafe fn double(&mut self) -> f64 {
        // SAFETY: as above.
        f64::from_bits(unsafe { self.next(true) })
    }

    /// # Safety
    /// The call that these are the arguments of has another one, a `long double`.
    pub unsafe fn quad(&mut self) -> u128 {
        // SAFETY: as above. On the stack it is aligned to its size.
        unsafe {
            if self.floating_at < 0 {
                let from = self.floating.offset(self.floating_at as isize);
                self.floating_at += 16;
                return from.cast::<u128>().read_unaligned();
            }
            let from = self.stack.map_addr(|a| (a + 15) & !15);
            self.stack = from.add(16);
            from.cast::<u128>().read()
        }
    }

    unsafe fn next(&mut self, floating: bool) -> u64 {
        let (saved, at, step) = if floating { (self.floating, &mut self.floating_at, 16) } else { (self.general, &mut self.general_at, 8) };
        // SAFETY: a register that was saved, or the next eight bytes on the stack.
        unsafe {
            if *at < 0 {
                let from = saved.offset(*at as isize);
                *at += step;
                return from.cast::<u64>().read();
            }
            let from = self.stack;
            self.stack = from.add(8);
            from.cast::<u64>().read()
        }
    }
}

/// What a call brought in registers. A handler puts its answer in both results: the function's type says which one the
/// caller reads.
#[repr(C, align(16))]
#[derive(Debug)]
pub struct Registers {
    x: [u64; 8],
    q: [u128; 8],
    result: u64,
    real: u64,
}

impl Registers {
    /// The first `N` arguments, which are whole numbers or pointers.
    pub fn first<const N: usize>(&self) -> [u64; N] {
        std::array::from_fn(|i| self.x[i])
    }

    /// The whole number or pointer in register `n` of the eight.
    pub fn whole(&self, n: usize) -> u64 {
        self.x[n]
    }

    /// The bits of the `float` in register `n` of the eight.
    pub fn real(&self, n: usize) -> u32 {
        self.q[n] as u32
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
            stack,
            general: self.x.as_ptr_range().end.cast(),
            floating: self.q.as_ptr_range().end.cast(),
            general_at: -8 * (8 - fixed as i32),
            floating_at: -128,
        }
    }
}

/// Where every function with variable arguments goes: x16 is its handler, an
/// `extern "C" fn(&mut Registers, *const u8, u64)`, and x17 the handler's last argument.
#[unsafe(naked)]
pub extern "C" fn variable() {
    naked_asm!(
        "stp x29, x30, [sp, #-224]!",
        "mov x29, sp",
        "stp x0, x1, [sp, #16]",
        "stp x2, x3, [sp, #32]",
        "stp x4, x5, [sp, #48]",
        "stp x6, x7, [sp, #64]",
        "stp q0, q1, [sp, #80]",
        "stp q2, q3, [sp, #112]",
        "stp q4, q5, [sp, #144]",
        "stp q6, q7, [sp, #176]",
        "stp xzr, xzr, [sp, #208]",
        "add x0, sp, #16",
        "add x1, sp, #224",
        "mov x2, x17",
        "blr x16",
        "ldr x0, [sp, #208]",
        "ldr d0, [sp, #216]",
        "ldp x29, x30, [sp], #224",
        "ret",
    )
}
