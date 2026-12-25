//! Small programs, assembled with clang from the source above each, run through the decoder.

use super::*;

/// Where a program returns to when it is done.
const DONE: u64 = 0xdead_0000;

/// Calls the code with these arguments (RDI, RSI, RDX, R8, R9) and answers the state it returns with
/// and how many instructions it ran.
fn call(code: &[u8], arguments: [u64; 5], ram: &mut Ram) -> (CpuState, usize) {
    let mut s = long();
    ram.poke(CODE, code);
    s.gpr[4] = STACK - 8;
    ram.poke(STACK - 8, &DONE.to_le_bytes());
    for (n, value) in [7, 6, 2, 8, 9].into_iter().zip(arguments) {
        s.gpr[n] = value;
    }
    let mut count = 0;
    while s.rip != DONE {
        let mut bytes = [0; 15];
        let len = ram.fetch(&s, s.rip, &mut bytes).expect("code");
        run(&mut s, ram, &bytes[..len]).unwrap_or_else(|e| panic!("{e:?} at {:x}", s.rip));
        count += 1;
        assert!(count < 1_000_000, "it doesn't end");
    }
    assert_eq!(s.gpr[4], STACK);
    (s, count)
}

/// ```asm
///   mov ecx, 1
/// 1: cmp rcx, rsi
///   jae 4f
///   mov eax, [rdi + rcx*4]
///   mov rdx, rcx
/// 2: test rdx, rdx
///   je 3f
///   mov r8d, [rdi + rdx*4 - 4]
///   cmp r8d, eax
///   jle 3f
///   mov [rdi + rdx*4], r8d
///   dec rdx
///   jmp 2b
/// 3: mov [rdi + rdx*4], eax
///   inc rcx
///   jmp 1b
/// 4: ret
/// ```
#[rustfmt::skip]
const SORT: [u8; 49] = [
    0xb9, 0x01, 0x00, 0x00, 0x00, 0x48, 0x39, 0xf1, 0x73, 0x26, 0x8b, 0x04, 0x8f, 0x48, 0x89, 0xca, 0x48, 0x85, 0xd2, 0x74, 0x13, 0x44,
    0x8b, 0x44, 0x97, 0xfc, 0x41, 0x39, 0xc0, 0x7e, 0x09, 0x44, 0x89, 0x04, 0x97, 0x48, 0xff, 0xca, 0xeb, 0xe8, 0x89, 0x04, 0x97, 0x48,
    0xff, 0xc1, 0xeb, 0xd5, 0xc3,
];

/// RDX:RAX = RDI:RSI * R8:R9, cut to 128 bits.
///
/// ```asm
///   push rbx
///   mov rax, rsi
///   mul r9
///   mov rbx, rdx
///   mov r10, rax
///   imul rdi, r9
///   imul rsi, r8
///   add rbx, rdi
///   add rbx, rsi
///   mov rdx, rbx
///   mov rax, r10
///   pop rbx
///   ret
/// ```
#[rustfmt::skip]
const MULTIPLY: [u8; 35] = [
    0x53, 0x48, 0x89, 0xf0, 0x49, 0xf7, 0xe1, 0x48, 0x89, 0xd3, 0x49, 0x89, 0xc2, 0x49, 0x0f, 0xaf, 0xf9, 0x49, 0x0f, 0xaf, 0xf0, 0x48,
    0x01, 0xfb, 0x48, 0x01, 0xf3, 0x48, 0x89, 0xda, 0x4c, 0x89, 0xd0, 0x5b, 0xc3,
];

/// RAX = the 64-bit FNV-1a hash of RSI bytes at RDI.
///
/// ```asm
///   movabs rax, 0xcbf29ce484222325
///   movabs r8, 0x100000001b3
///   lea rcx, [rsi]
///   jrcxz 2f
/// 1: movzx edx, byte ptr [rdi]
///   add rdi, 1
///   xor rax, rdx
///   imul rax, r8
///   loop 1b
/// 2: ret
/// ```
#[rustfmt::skip]
const HASH: [u8; 42] = [
    0x48, 0xb8, 0x25, 0x23, 0x22, 0x84, 0xe4, 0x9c, 0xf2, 0xcb, 0x49, 0xb8, 0xb3, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x48, 0x8d,
    0x0e, 0xe3, 0x10, 0x0f, 0xb6, 0x17, 0x48, 0x83, 0xc7, 0x01, 0x48, 0x31, 0xd0, 0x49, 0x0f, 0xaf, 0xc0, 0xe2, 0xf0, 0xc3,
];

/// RAX = RDI factorial, calling itself.
///
/// ```asm
/// fact: push rbp
///   mov rbp, rsp
///   sub rsp, 16
///   mov [rbp - 8], rdi
///   mov eax, 1
///   cmp rdi, 1
///   jbe 1f
///   dec rdi
///   call fact
///   imul rax, [rbp - 8]
/// 1: leave
///   ret
/// ```
#[rustfmt::skip]
const FACTORIAL: [u8; 38] = [
    0x55, 0x48, 0x89, 0xe5, 0x48, 0x83, 0xec, 0x10, 0x48, 0x89, 0x7d, 0xf8, 0xb8, 0x01, 0x00, 0x00, 0x00, 0x48, 0x83, 0xff, 0x01, 0x76,
    0x0d, 0x48, 0xff, 0xcf, 0xe8, 0xe1, 0xff, 0xff, 0xff, 0x48, 0x0f, 0xaf, 0x45, 0xf8, 0xc9, 0xc3,
];

/// Copies RDX bytes from RSI to RDI and answers RDI.
///
/// ```asm
///   mov rax, rdi
///   mov rcx, rdx
///   shr rcx, 3
///   and edx, 7
///   rep movsq
///   mov ecx, edx
///   rep movsb
///   ret
/// ```
const COPY: [u8; 21] =
    [0x48, 0x89, 0xf8, 0x48, 0x89, 0xd1, 0x48, 0xc1, 0xe9, 0x03, 0x83, 0xe2, 0x07, 0xf3, 0x48, 0xa5, 0x89, 0xd1, 0xf3, 0xa4, 0xc3];

/// RAX = RSI:RDI / RDX and RDX the remainder, a bit at a time.
///
/// ```asm
///   mov r8, rdx
///   mov rdx, rsi
///   mov rax, rdi
///   mov ecx, 64
/// 1: add rax, rax
///   adc rdx, rdx
///   sbb r9, r9
///   mov r10, rdx
///   sub r10, r8
///   sbb r9, 0
///   jc 2f
///   mov rdx, r10
///   inc rax
/// 2: dec ecx
///   jnz 1b
///   ret
/// ```
#[rustfmt::skip]
const DIVIDE: [u8; 46] = [
    0x49, 0x89, 0xd0, 0x48, 0x89, 0xf2, 0x48, 0x89, 0xf8, 0xb9, 0x40, 0x00, 0x00, 0x00, 0x48, 0x01, 0xc0, 0x48, 0x11, 0xd2, 0x4d, 0x19,
    0xc9, 0x49, 0x89, 0xd2, 0x4d, 0x29, 0xc2, 0x49, 0x83, 0xd9, 0x00, 0x72, 0x06, 0x4c, 0x89, 0xd2, 0x48, 0xff, 0xc0, 0xff, 0xc9, 0x75,
    0xe1, 0xc3,
];

/// Numbers that look random, the same every time.
fn numbers(seed: u64) -> impl Iterator<Item = u64> {
    std::iter::successors(Some(seed), |n| Some(n.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f)))
        .map(|n| n ^ n >> 31)
        .skip(1)
}

#[test]
fn a_sort() {
    let mut ram = Ram::default();
    let mut values: Vec<i32> = numbers(1).take(60).map(|n| n as i32).collect();
    ram.poke(DATA, &values.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>());
    call(&SORT, [DATA, 60, 0, 0, 0], &mut ram);
    values.sort_unstable();
    let sorted: Vec<i32> = (0..60).map(|i| ram.peek(DATA + 4 * i, 4) as i32).collect();
    assert_eq!(sorted, values);
}

#[test]
fn a_128_bit_multiply() {
    let n: Vec<u64> = numbers(2).take(400).collect();
    for n in n.as_chunks::<4>().0 {
        let (s, count) = call(&MULTIPLY, [n[0], n[1], 0, n[2], n[3]], &mut Ram::default());
        let wide = |hi: u64, lo: u64| u128::from(hi) << 64 | u128::from(lo);
        assert_eq!(wide(s.gpr[2], s.gpr[0]), wide(n[0], n[1]).wrapping_mul(wide(n[2], n[3])));
        assert_eq!(count, 13);
    }
}

#[test]
fn a_hash() {
    // The published FNV-1a test values for "", "a" and "foobar".
    for (text, hash) in [("", 0xcbf2_9ce4_8422_2325), ("a", 0xaf63_dc4c_8601_ec8c), ("foobar", 0x8594_4171_f739_67e8)] {
        let mut ram = Ram::default();
        ram.poke(DATA, text.as_bytes());
        assert_eq!(call(&HASH, [DATA, text.len() as u64, 0, 0, 0], &mut ram).0.gpr[0], hash, "{text}");
    }
}

#[test]
fn a_recursive_call() {
    assert_eq!(call(&FACTORIAL, [20, 0, 0, 0, 0], &mut Ram::default()).0.gpr[0], 2_432_902_008_176_640_000);
}

#[test]
fn a_copy() {
    for plain in [false, true] {
        for len in [0, 1, 7, 8, 4099] {
            let mut ram = Ram { plain, ..Ram::default() };
            let text: Vec<u8> = numbers(len).take(len as usize).map(|n| n as u8).collect();
            ram.poke(DATA + 5, &text);
            let (s, _) = call(&COPY, [DATA + 0x2003, DATA + 5, len, 0, 0], &mut ram);
            assert_eq!(s.gpr[0], DATA + 0x2003);
            assert!((0..len).all(|i| ram.peek(DATA + 0x2003 + i, 1) as u8 == text[i as usize]));
            assert_eq!(ram.peek(DATA + 0x2003 + len, 1), 0);
        }
    }
}

#[test]
fn a_long_division() {
    let n: Vec<u64> = numbers(3).take(150).collect();
    for n in n.as_chunks::<3>().0 {
        // The quotient fits when the upper half is less than the divisor.
        let (divisor, upper, lower) = (n[0] | 1 << 63, n[1] >> 1, n[2]);
        let (s, _) = call(&DIVIDE, [lower, upper, divisor, 0, 0], &mut Ram::default());
        let (dividend, divisor) = (u128::from(upper) << 64 | u128::from(lower), u128::from(divisor));
        assert_eq!((u128::from(s.gpr[0]), u128::from(s.gpr[2])), (dividend / divisor, dividend % divisor));
    }
}
