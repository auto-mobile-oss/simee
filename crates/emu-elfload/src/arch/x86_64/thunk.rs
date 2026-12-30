//! The x86-64 code that is written at run time, as bytes. Assembled by hand and not proved: the tests run it and check
//! what it does to the registers. It is the half of `arm64::thunk` that x86-64 needs: a library's own code is never
//! rewritten (no instruction of it can't stay), so what is written here is what stands for what the host doesn't
//! have, and the entries that a native method or a function with `...` reaches.

/// What code is written in: bytes.
pub type Unit = u8;

/// The room each piece of code takes at most: 42 bytes, rounded up to the 16 that code is aligned to.
pub const EACH: usize = 48;

/// An argument of a native method that is on the stack: its first letter in the signature, and its place there, counted in
/// the eight bytes that each takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Moved {
    pub kind: u8,
    pub at: u32,
}

/// `movabs reg, value` for the 64-bit register with this number (0 to 15).
fn movabs(register: u8, value: u64) -> [u8; 10] {
    let mut code = [0; 10];
    // REX.W, with REX.B for r8 to r15, then B8 plus the low three bits of the register.
    code[0] = 0x48 | u8::from(register > 7);
    code[1] = 0xb8 | register & 7;
    code[2..].copy_from_slice(&value.to_le_bytes());
    code
}

/// `jmp reg` for rax: the one register no argument is in, and none of these is called with variable arguments' count.
const JMP_RAX: [u8; 2] = [0xff, 0xe0];

/// Jumps to `to` with these in rdi, rsi and rdx.
pub fn call(arguments: [u64; 3], to: u64) -> Vec<Unit> {
    let [a, b, c] = arguments;
    // rdi is 7, rsi 6, rdx 2, rax 0.
    [movabs(7, a), movabs(6, b), movabs(2, c), movabs(0, to)].concat().into_iter().chain(JMP_RAX).collect()
}

/// A registered native's entry: jumps to `enter` with the library's function in r10 and the library in r11.
pub fn native(function: u64, library: u64, enter: u64) -> Vec<Unit> {
    [movabs(10, function), movabs(11, library), movabs(0, enter)].concat().into_iter().chain(JMP_RAX).collect()
}

/// A function with variable arguments: jumps to `enter` with `handler` in r10 and its last argument in r11.
pub fn variable(handler: u64, which: u64, enter: u64) -> Vec<Unit> {
    native(handler, which, enter)
}

/// What a library's JNI environment has for a function that only needs ART's environment in place of its own: the
/// library's environment keeps ART's after its table (`jni::Guest`), so this loads it into rdi and jumps through the
/// function `n` of ART's table. Every other register is left as the library passed it.
pub fn forwarding(n: u32) -> Vec<Unit> {
    let mut code = vec![0x48, 0x8b, 0x7f, 0x08, 0x48, 0x8b, 0x07, 0xff, 0xa0];
    code.extend((n * 8).to_le_bytes());
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn movabs_encodes_each_register() {
        assert_eq!(movabs(7, 0x1122_3344_5566_7788), [0x48, 0xbf, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11]);
        assert_eq!(movabs(0, 1)[..2], [0x48, 0xb8]);
        assert_eq!(movabs(10, 1)[..2], [0x49, 0xba]);
        assert_eq!(movabs(11, 1)[..2], [0x49, 0xbb]);
    }

    #[test]
    fn a_forwarding_piece_loads_arts_environment_and_jumps_through_its_table() {
        // mov rdi, [rdi + 8]; mov rax, [rdi]; jmp [rax + 8 * 215]
        assert_eq!(forwarding(215), [0x48, 0x8b, 0x7f, 0x08, 0x48, 0x8b, 0x07, 0xff, 0xa0, 0xb8, 0x06, 0x00, 0x00]);
        assert!(forwarding(0).len() <= EACH);
    }

    #[test]
    fn a_piece_fits_its_room() {
        assert_eq!(call([1, 2, 3], 4).len(), 42);
        assert_eq!(native(1, 2, 3).len(), 32);
        assert!(call([0; 3], 0).len() <= EACH);
    }
}
