//! The arm64 code that is written at run time, as words. Assembled by hand and not proved: the tests run it and check
//! what it does to the registers. Branches come from `emu-elfmath`, which refuses one that doesn't reach.

use emu_elfmath::branch;

/// What code is written in: words of four bytes.
pub type Unit = u32;

/// The room each piece of code takes at most: 17 instructions.
pub const EACH: usize = 68;

/// `br x16`
const BR_X16: u32 = 0xd61f_0200;

/// Puts `value` in register `to`: a `movz` and three `movk`.
fn address(to: u32, value: u64) -> [u32; 4] {
    [0, 1, 2, 3].map(|i| {
        let half = (value >> (16 * i) & 0xffff) as u32;
        (if i == 0 { 0xd280_0000 } else { 0xf280_0000 }) | i << 21 | half << 5 | to
    })
}

/// Jumps to `to` with these in x0, x1 and x2.
pub fn call(arguments: [u64; 3], to: u64) -> Vec<u32> {
    let [a, b, c] = arguments;
    [address(0, a), address(1, b), address(2, c), address(16, to)].concat().into_iter().chain([BR_X16]).collect()
}

/// A registered native's entry: jumps to `enter` with the library's function in x16 and the library in x17.
pub fn native(function: u64, library: u64, enter: u64) -> Vec<u32> {
    // br x15
    [address(16, function), address(17, library), address(15, enter)].concat().into_iter().chain([0xd61f_01e0]).collect()
}

/// An argument that Apple put on the stack: its first letter in the signature, and its place there counted in its size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Moved {
    pub kind: u8,
    pub at: u32,
}

/// As [`native`], for a function with arguments on the stack: Apple gives each its own size there, Android eight bytes.
/// `next` is `enter`, or the function itself when it is a critical one.
pub fn stacked(moved: &[Moved], function: u64, library: u64, next: u64) -> Vec<u32> {
    let room = (moved.len() as u32 * 8).next_multiple_of(16);
    // stp x29, x30, [sp, #-16]!; mov x29, sp; sub sp, sp, #room
    let mut code = vec![0xa9bf_7bfd, 0x9100_03fd, 0xd100_03ff | room << 10];
    for (i, m) in (0..).zip(moved) {
        // ldrb, ldrsb, ldrh, ldrsh, ldr w and ldr x: x15 from x29, with the offset counted in the size.
        let (load, size) = match m.kind {
            b'Z' => (0x3940_03af, 1),
            b'B' => (0x39c0_03af, 1),
            b'C' => (0x7940_03af, 2),
            b'S' => (0x79c0_03af, 2),
            b'I' | b'F' => (0xb940_03af, 4),
            _ => (0xf940_03af, 8),
        };
        // Past the two registers saved above; then str x15, [sp, #i * 8].
        code.extend([load | (16 / size + m.at) << 10, 0xf900_03ef | i << 10]);
    }
    code.extend([address(16, function), address(17, library), address(15, next)].concat());
    code.extend([0xd63f_01e0, 0x9100_03bf, 0xa8c1_7bfd, 0xd65f_03c0]); // blr x15; mov sp, x29; ldp x29, x30, [sp], #16; ret
    code
}

/// A function with variable arguments: jumps to `enter` with `handler` in x16 and its last argument in x17.
pub fn variable(handler: u64, which: u64, enter: u64) -> Vec<u32> {
    native(handler, which, enter)
}

/// `forward(n)` for a function whose fourth argument is narrower than a register: Apple's code counts on its caller to
/// have extended it, and Android's callers don't.
pub fn narrow(n: u32) -> Option<Vec<u32>> {
    let extend = match n {
        9 | 105 | 155 => 0x5300_1c63, // uxtb w3, w3
        106 | 156 => 0x1300_1c63,     // sxtb w3, w3
        107 | 157 => 0x5300_3c63,     // uxth w3, w3
        108 | 158 => 0x1300_3c63,     // sxth w3, w3
        _ => return None,
    };
    Some([extend].into_iter().chain(forward(n)).collect())
}

/// What a library's JNI environment has for function `n` that takes ART's environment in place of its own: `narrow`,
/// or else `forward`.
pub fn forwarding(n: u32) -> Vec<u32> {
    narrow(n).unwrap_or_else(|| forward(n).into())
}

/// Jumps to `to` with the bytes in these registers extended, as Apple's code has its callers do.
pub fn extended(registers: &[u32], to: u64) -> Vec<u32> {
    // and wN, wN, #0xff
    registers.iter().map(|r| 0x1200_1c00 | r << 5 | r).chain(address(16, to)).chain([BR_X16]).collect()
}

/// A JNI function for a library: the real environment, 8 bytes into the library's own, takes its place in x0, and its
/// function `n` is jumped to.
pub fn forward(n: u32) -> [u32; 4] {
    // ldr x0, [x0, #8]; ldr x16, [x0]; ldr x16, [x16, #n * 8]
    [0xf940_0400, 0xf940_0010, 0xf940_0210 | n << 10, BR_X16]
}

/// What takes the place of `mrs xN, TPIDR_EL0` at `site`, written at `at`: xN is what the thread keeps under `key`,
/// and no other register changes. A thread that has nothing there yet calls `slow`, which keeps every register but x30.
/// `None` when a branch doesn't reach, or the key is past what one load can name.
pub fn read(register: u32, key: u64, slow: u64, at: u64, site: u64) -> Option<Vec<u32>> {
    let n = register;
    if n > 30 || key >= 4096 {
        return None;
    }
    let mut code = vec![
        0xd53b_d060 | n,                               // mrs xN, TPIDRRO_EL0
        0x927d_f000 | n << 5 | n,                      // and xN, xN, #~7
        0xf940_0000 | (key as u32) << 10 | n << 5 | n, // ldr xN, [xN, #key * 8]
        0xb400_0040 | n,                               // cbz xN, .+8
        branch(at + 16, site + 4)?,
        0xf81f_0ffe, // str x30, [sp, #-16]!
    ];
    code.extend(address(30, slow));
    code.extend([0xd63f_03c0, 0xf841_07fe]); // blr x30; ldr x30, [sp], #16
    code.push(branch(at + 4 * code.len() as u64, at)?);
    Some(code)
}

/// What takes the place of `mrs xN, CTR_EL0` at `site`, written at `at`: both caches' lines have 64 bytes, as on every Mac
/// with an arm64 processor, and code that was changed has to be cleaned from both.
pub fn caches(register: u32, at: u64, site: u64) -> Option<Vec<u32>> {
    // mov wN, #0x40004: IminLine and DminLine are 4, 16 words
    Some(vec![0x320e_83e0 | register, branch(at + 4, site + 4)?])
}

/// What takes the place of `svc` at `site`, written at `at`: `entry` does what the kernel would, and changes x0 alone.
pub fn kernel(entry: u64, at: u64, site: u64) -> Option<Vec<u32>> {
    let mut code = vec![0xf81f_0ffe]; // str x30, [sp, #-16]!
    code.extend(address(30, entry));
    code.extend([0xd63f_03c0, 0xf841_07fe]); // blr x30; ldr x30, [sp], #16
    code.push(branch(at + 4 * code.len() as u64, site + 4)?);
    Some(code)
}

/// Where a thread-local variable is, for the code that asks (TLSDESC): given its descriptor in x0, answers the
/// variable's distance from the thread pointer, and changes no other register. The descriptor's second word leads to
/// two more: the slot of the library's block, in bytes from the thread pointer, and the variable's place in the block.
/// A thread without the block calls `slow`, as in `read`, and starts again.
pub fn variable_place(key: u64, slow: u64) -> Option<Vec<u32>> {
    if key >= 4096 {
        return None;
    }
    let mut code = vec![
        0xa9bf_0be1,                      // stp x1, x2, [sp, #-16]!
        0xf940_0401,                      // ldr x1, [x0, #8]
        0xd53b_d062,                      // mrs x2, TPIDRRO_EL0
        0x927d_f042,                      // and x2, x2, #~7
        0xf940_0042 | (key as u32) << 10, // ldr x2, [x2, #key * 8]
        0xb400_0002 | 10 << 5,            // cbz x2, slow
        0xf940_0021,                      // ldr x1, [x1]
        0xf861_6841,                      // ldr x1, [x2, x1]
        0xb400_0001 | 7 << 5,             // cbz x1, slow
        0xcb02_0021,                      // sub x1, x1, x2
        0xf940_0400,                      // ldr x0, [x0, #8]
        0xf940_0400,                      // ldr x0, [x0, #8]
        0x8b01_0000,                      // add x0, x0, x1
        0xa8c1_0be1,                      // ldp x1, x2, [sp], #16
        0xd65f_03c0,                      // ret
        0xa8c1_0be1,                      // slow: ldp x1, x2, [sp], #16
        0xf81f_0ffe,                      // str x30, [sp, #-16]!
    ];
    code.extend(address(30, slow));
    code.extend([0xd63f_03c0, 0xf841_07fe]); // blr x30; ldr x30, [sp], #16
    code.push(branch(4 * code.len() as u64, 0)?);
    Some(code)
}
