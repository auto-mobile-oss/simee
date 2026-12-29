//! The x86-64 entries, run on the host that is x86-64: what each does to the registers and the stack.

use std::arch::naked_asm;

use crate::arch::x86_64::calls::Registers;
use crate::arch::x86_64::thunk;
use crate::arch::{caller_address, native_entry, variadic};
use crate::sys;

/// Code that can be run: `code`, copied to pages that are read and executed.
fn executable(code: &[u8]) -> usize {
    let at = sys::map(4096, sys::READ | sys::WRITE).unwrap();
    // SAFETY: the pages just made, and 4096 bytes are room for a piece.
    unsafe {
        std::ptr::copy_nonoverlapping(code.as_ptr(), at, code.len());
        assert_eq!(sys::mprotect(at.cast(), 4096, sys::READ | sys::EXECUTE), 0);
    }
    at as usize
}

/// Adds its arguments after the first, which says how many: whole ones and doubles, alternately; answers the sum as a
/// double and the count of whole ones as the whole answer.
unsafe extern "C" fn sum_with(r: &mut Registers, stack: *const u8, _last: u64) {
    let [count] = r.first::<1>();
    let mut arguments = r.after(stack, 1);
    let (mut total, mut whole) = (0.0, 0);
    for i in 0..count {
        // SAFETY: the test calls with `count` arguments of these kinds.
        total += unsafe {
            if i % 2 == 0 {
                whole += 1;
                arguments.whole() as f64
            } else {
                arguments.double()
            }
        };
    }
    r.answer(whole);
    r.answer_real(total.to_bits());
}

variadic! { sum, sum_with; }

type Sum<R> = unsafe extern "C" fn(u64, ...) -> R;

#[test]
fn variable_arguments_come_from_registers_and_the_stack() {
    // SAFETY: `sum` takes `...` and these arguments are as many as it is told.
    unsafe {
        let f: Sum<f64> = std::mem::transmute(sum as *const ());
        // Two whole and one double, all in registers.
        assert_eq!(f(3, 1u64, 0.5f64, 2u64), 3.5);
        // Ten of each: past the six registers and the eight vector ones, onto the stack, in the order they were given.
        let all = f(
            20, 1u64, 0.5f64, 2u64, 0.5f64, 3u64, 0.5f64, 4u64, 0.5f64, 5u64, 0.5f64, 6u64, 0.5f64, 7u64, 0.5f64, 8u64, 0.5f64, 9u64,
            0.5f64, 10u64, 0.5f64,
        );
        assert_eq!(all, 55.0 + 5.0);
        let whole: Sum<u64> = std::mem::transmute(sum as *const ());
        assert_eq!(whole(5, 7u64, 1.5f64, 8u64, 1.5f64, 9u64), 3);
    }
}

#[test]
fn doubles_fill_the_vector_registers_and_then_the_stack() {
    // SAFETY: as above; 12 doubles: the 9th is the first on the stack (one count in a whole register, eight vector ones).
    unsafe {
        let g: unsafe extern "C" fn(u64, ...) -> f64 = std::mem::transmute(doubles as *const ());
        assert_eq!(g(12, 1.0f64, 2.0f64, 3.0f64, 4.0f64, 5.0f64, 6.0f64, 7.0f64, 8.0f64, 9.0f64, 10.0f64, 11.0f64, 12.0f64), 78.0);
    }
}

unsafe extern "C" fn doubles_with(r: &mut Registers, stack: *const u8, _last: u64) {
    let [count] = r.first::<1>();
    let mut arguments = r.after(stack, 1);
    // SAFETY: the test gives `count` doubles.
    let total: f64 = (0..count).map(|_| unsafe { arguments.double() }).sum();
    r.answer_real(total.to_bits());
}

variadic! { doubles, doubles_with; }

unsafe extern "C" fn quad_with(r: &mut Registers, stack: *const u8, _last: u64) {
    let mut arguments = r.after(stack, 0);
    // SAFETY: the test gives one 16-byte vector in a vector register.
    let bits = unsafe { arguments.quad() };
    r.answer((bits >> 64) as i64);
}

variadic! { quad, quad_with; }

#[test]
fn a_long_double_is_one_vector_register() {
    use std::arch::x86_64::{__m128i, _mm_set_epi64x};
    // SAFETY: `quad` takes `...`, and one vector.
    unsafe {
        let f: unsafe extern "C" fn(__m128i, ...) -> u64 = std::mem::transmute(quad as *const ());
        // The high half of the 128 bits is what it answers.
        assert_eq!(f(_mm_set_epi64x(0x3fff_0000_0000_0000, 0)), 0x3fff_0000_0000_0000);
    }
}

unsafe extern "C" fn open_from(_name: u64, _flags: u64, caller: u64) -> u64 {
    caller
}

caller_address!(
    /// Answers where it was called from.
    open, open_from, 2
);

/// Calls `open` and returns what it answered, at a known place in this function.
#[unsafe(naked)]
extern "C" fn calls_open() -> u64 {
    // `sub` takes 4 bytes and the `call` 5, so the return address is 9 bytes in.
    naked_asm!("sub rsp, 8", "call {open}", "add rsp, 8", "ret", open = sym open)
}

#[test]
fn the_caller_is_told_where_it_called_from() {
    assert_eq!(calls_open() as usize, calls_open as *const () as usize + 9);
}

/// What the library's function sees: the guest it was given, and every argument that follows.
#[derive(Debug, PartialEq)]
struct Seen {
    first: u64,
    rest: [u64; 5],
    stacked: [u64; 2],
    double: f64,
}

static SEEN: std::sync::Mutex<Option<Seen>> = std::sync::Mutex::new(None);

extern "C" fn function(first: u64, a: u64, b: u64, c: u64, d: u64, e: u64, s1: u64, s2: u64, x: f64) -> u64 {
    *SEEN.lock().unwrap() = Some(Seen { first, rest: [a, b, c, d, e], stacked: [s1, s2], double: x });
    first + a + b + c + d + e + s1 + s2
}

/// The guest for an environment and a library: environment times the library's number.
extern "C" fn guest(env: u64, library: u64) -> u64 {
    env * library
}

native_entry!(enter, guest);

#[test]
fn a_native_gets_its_guest_in_place_of_the_environment() {
    let piece = executable(&thunk::native(function as *const () as u64, 7, enter as *const () as u64));
    // SAFETY: a piece of code that, from ART's call, enters `function`; this stands in for ART.
    let answer = unsafe {
        let call: extern "C" fn(u64, u64, u64, u64, u64, u64, u64, u64, f64) -> u64 = std::mem::transmute(piece);
        call(6, 1, 2, 3, 4, 5, 100, 200, 2.5)
    };
    assert_eq!(answer, 6 * 7 + 15 + 300);
    assert_eq!(*SEEN.lock().unwrap(), Some(Seen { first: 42, rest: [1, 2, 3, 4, 5], stacked: [100, 200], double: 2.5 }));
}

#[test]
fn the_piece_that_stands_for_a_missing_function_goes_to_its_handler_with_three_arguments() {
    extern "C" fn handler(a: u64, b: u64, c: u64) -> u64 {
        a * 10_000 + b * 100 + c
    }
    let piece = executable(&thunk::call([1, 2, 3], handler as *const () as u64));
    // SAFETY: code that jumps to `handler` with its three arguments; called with none.
    let answer = unsafe { std::mem::transmute::<usize, extern "C" fn() -> u64>(piece)() };
    assert_eq!(answer, 10_203);
}
