//! The host bytes of a few blocks. A change to them is meant or a mistake: read the listing.

use iced_x86::{Decoder, DecoderOptions, Instruction};

use super::{block, kernel, user};
use crate::*;

/// Instructions one by one, so that a difference shows where it is.
fn listing(code: &[u8]) -> Vec<String> {
    let all: Vec<Instruction> = Decoder::with_ip(64, code, 0, DecoderOptions::NONE).into_iter().collect();
    all.iter().map(|i| code[i.ip() as usize..i.next_ip() as usize].iter().map(|b| format!("{b:02x}")).collect()).collect()
}

#[track_caller]
fn golden(key: &Key, source: &[u8], expected: &[&str]) -> Unit {
    let (unit, _) = block(key, source).expect("a block");
    let got = listing(&unit.code);
    assert_eq!(got, expected.iter().map(|s| s.replace(' ', "")).collect::<Vec<_>>(), "{got:#?}\n{:#x?}\n{:#x?}", unit.exits, unit.points);
    unit
}

#[test]
fn a_load_and_a_loop() {
    // again: add rax, [rsi + rcx*8]; dec rcx; jne again
    let unit = golden(&user(), &[0x48, 0x03, 0x04, 0xce, 0x48, 0xff, 0xc9, 0x75, 0xf7], &[]);
    assert_eq!(unit.source_len, 9);
}

#[test]
fn a_compare_waits_for_its_branch() {
    // cmp edi, 5; mov [rsp+8], rbx; je +0x10
    golden(&user(), &[0x83, 0xff, 5, 0x48, 0x89, 0x5c, 0x24, 8, 0x74, 0x10], &[]);
}

#[test]
fn a_function_enters_and_leaves() {
    // push rbp; mov rbp, rsp; mov eax, [rip + 0x100]; pop rbp; ret, in the kernel
    golden(&kernel(), &[0x55, 0x48, 0x89, 0xe5, 0x8b, 0x05, 0, 1, 0, 0, 0x5d, 0xc3], &[]);
}

#[test]
fn registers_that_live_in_the_area() {
    // mov r10d, [r11 + r13]; add r10, r13; xor r11d, r11d; hlt
    golden(&user(), &[0x47, 0x8b, 0x14, 0x2b, 0x4d, 0x01, 0xea, 0x45, 0x31, 0xdb, 0xf4], &[]);
}
