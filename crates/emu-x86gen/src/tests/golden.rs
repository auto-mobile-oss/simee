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
    let unit = golden(
        &user(),
        &[0x48, 0x03, 0x04, 0xce, 0x48, 0xff, 0xc9, 0x75, 0xf7],
        &[
            "4989c3",
            "9f",
            "0f90c0",
            "656689042508080000",
            "4c89d8",
            "4c8d14ce",
            "4d89d3",
            "49c1eb07",
            "4181e3e03f0000",
            "654d339300a00000",
            "4981faf80f0000",
            "0f8732000000",
            "654d039310a00000",
            "490302",
            "48ffc9",
            "4989cb",
            "658b0c2500080000",
            "e305",
            "e92a000000",
            "4c89d9",
            "90",
            "0f852d000000",
            "0f1f00",
            "e93d000000",
            "4c8d14ce",
            "41bb08000400",
            "65ff142580080000",
            "4f8d141a",
            "ebbe",
            "4c89d9",
            "65ff142588080000",
            "ebcc",
            "49bb00715634127f0000",
            "41ba00000000",
            "65ff142598080000",
            "49bb09715634127f0000",
            "41ba01000000",
            "65ff142598080000",
        ],
    );
    assert_eq!(unit.source_len, 9);
}

#[test]
fn a_compare_waits_for_its_branch() {
    // cmp edi, 5; mov [rsp+8], rbx; je +0x10
    golden(
        &user(),
        &[0x83, 0xff, 5, 0x48, 0x89, 0x5c, 0x24, 8, 0x74, 0x10],
        &[
            "4d8d5508",
            "654c33142560080000",
            "4981faf80f0000",
            "0f871e000000",
            "654c03142570080000",
            "49891a",
            "83ff05",
            "90",
            "0f8420000000",
            "0f1f00",
            "e930000000",
            "4d8d5508",
            "41bb08000d00",
            "65ff142580080000",
            "4f8d141a",
            "ebd3",
            "49bb1a715634127f0000",
            "41ba00000000",
            "65ff142598080000",
            "49bb0a715634127f0000",
            "41ba01000000",
            "65ff142598080000",
        ],
    );
}

#[test]
fn a_function_enters_and_leaves() {
    // push rbp; mov rbp, rsp; mov eax, [rip + 0x100]; pop rbp; ret, in the kernel
    golden(&kernel(), &[0x55, 0x48, 0x89, 0xe5, 0x8b, 0x05, 0, 1, 0, 0, 0x5d, 0xc3], &[]);
}

#[test]
fn registers_that_live_in_the_area() {
    // mov r10d, [r11 + r13]; add r10, r13; xor r11d, r11d; hlt
    golden(
        &user(),
        &[0x47, 0x8b, 0x14, 0x2b, 0x4d, 0x01, 0xea, 0x45, 0x31, 0xdb, 0xf4],
        &[
            "4989c3",
            "9f",
            "0f90c0",
            "656689042508080000",
            "4c89d8",
            "654c8b142558000000",
            "654c8b1c2568000000",
            "4f8d141a",
            "4d89d3",
            "49c1eb07",
            "4181e3e03f0000",
            "654d339300a00000",
            "4981fafc0f0000",
            "0f874c000000",
            "654d039310a00000",
            "458b1a",
            "654c891c2550000000",
            "654c8b1c2568000000",
            "654c011c2550000000",
            "654c8b142558000000",
            "654c8b1c2558000000",
            "4531da",
            "654c89142558000000",
            "65ff142590080000",
            "654c8b142558000000",
            "654c8b1c2568000000",
            "4f8d141a",
            "41bb04000400",
            "65ff142580080000",
            "4f8d141a",
            "eb92",
        ],
    );
}
