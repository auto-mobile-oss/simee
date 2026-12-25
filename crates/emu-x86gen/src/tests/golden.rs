//! The host bytes of a few blocks. A change to them is meant or a mistake: read the listing.

use emu_x86dec::Model;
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
            "cc",
            "cc",
            "cc",
            "cc",
            "cc",
            "cc",
            "cc",
            "cc",
            "4989cb",
            "658b0c259ce50100",
            "8d49f9",
            "e305",
            "e96f000000",
            "4c89d9",
            "4989c3",
            "9f",
            "0f90c0",
            "656689042508080000",
            "4c89d8",
            "4c8d14ce",
            "4d89d3",
            "49c1eb07",
            "4181e3e03f0000",
            "654d339300900100",
            "4981faf80f0000",
            "0f874d000000",
            "654d039310900100",
            "490302",
            "48ffc9",
            "4989cb",
            "658b0c2500040000",
            "e305",
            "e945000000",
            "4c89d9",
            "90",
            "0f8548000000",
            "0f1f00",
            "e958000000",
            "4c89d9",
            "49bb00715634127f0000",
            "41ba4e040000",
            "65ff2425a0080000",
            "4c8d14ce",
            "41bb08000400",
            "65ff142580080000",
            "4f8d141a",
            "eba3",
            "4c89d9",
            "65ff142588080000",
            "ebb1",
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
            "cc",
            "cc",
            "cc",
            "cc",
            "cc",
            "cc",
            "cc",
            "cc",
            "4989cb",
            "658b0c259ce50100",
            "8d49f9",
            "e305",
            "e93b000000",
            "4c89d9",
            "4d8d5508",
            "654c33142560080000",
            "4981faf80f0000",
            "0f8739000000",
            "654c03142570080000",
            "49891a",
            "83ff05",
            "90",
            "0f843b000000",
            "0f1f00",
            "e94b000000",
            "4c89d9",
            "49bb00715634127f0000",
            "41ba4e040000",
            "65ff2425a0080000",
            "4d8d5508",
            "41bb08000d00",
            "65ff142580080000",
            "4f8d141a",
            "ebb8",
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
    golden(
        &kernel(),
        &[0x55, 0x48, 0x89, 0xe5, 0x8b, 0x05, 0, 1, 0, 0, 0x5d, 0xc3],
        &[
            "cc",
            "cc",
            "cc",
            "cc",
            "cc",
            "cc",
            "cc",
            "cc",
            "4989cb",
            "658b0c25d0580000",
            "8d49f9",
            "e305",
            "e9f4000000",
            "4c89d9",
            "4989c3",
            "9f",
            "0f90c0",
            "656689042508080000",
            "4c89d8",
            "4d8d55f8",
            "654c33142540080000",
            "4981faf80f0000",
            "0f87dc000000",
            "654c03142550080000",
            "49892a",
            "4d8d6df8",
            "4c89ed",
            "6548813c258016000000402381",
            "0f85d1000000",
            "654c8b142590160000",
            "418b820a020000",
            "4d89ea",
            "654c33142540080000",
            "4981faf80f0000",
            "0f87c5000000",
            "654c03142550080000",
            "498b2a",
            "4d8d6d08",
            "65833c250004000000",
            "0f85c0000000",
            "4d89ea",
            "654c33142540080000",
            "4981faf80f0000",
            "0f87b4000000",
            "654c03142550080000",
            "4d8b1a",
            "4d89da",
            "49c1fa2f",
            "49ffc2",
            "4983fa01",
            "0f87ae000000",
            "4989c2",
            "650fb7042508080000",
            "047f",
            "9e",
            "4c89d0",
            "4d8d6d08",
            "41ba42040000",
            "c3",
            "4c89d9",
            "49c7c300412381",
            "41ba42040000",
            "65ff2425a0080000",
            "4d8d55f8",
            "41bb08000b00",
            "65ff142580080000",
            "4f8d141a",
            "e912ffffff",
            "49c7c20a422381",
            "41bb04000200",
            "65ff142580080000",
            "4d89da",
            "e91bffffff",
            "4d89ea",
            "41bb08000a00",
            "65ff142580080000",
            "4f8d141a",
            "e92affffff",
            "65ff142588080000",
            "e933ffffff",
            "4d89ea",
            "41bb08000a00",
            "65ff142580080000",
            "4f8d141a",
            "e93bffffff",
            "4989c3",
            "650fb7042508080000",
            "047f",
            "9e",
            "4c89d8",
            "49c7c30b412381",
            "65ff2425e8080000",
        ],
    );
}

#[test]
fn registers_that_live_in_the_area() {
    // mov r10d, [r11 + r13]; add r10, r13; xor r11d, r11d; hlt
    golden(
        &user(),
        &[0x47, 0x8b, 0x14, 0x2b, 0x4d, 0x01, 0xea, 0x45, 0x31, 0xdb, 0xf4],
        &[
            "cc",
            "cc",
            "cc",
            "cc",
            "cc",
            "cc",
            "cc",
            "cc",
            "4989cb",
            "658b0c259ce50100",
            "8d49f9",
            "e305",
            "e9a5000000",
            "4c89d9",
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
            "654d339300900100",
            "4981fafc0f0000",
            "0f8771000000",
            "654d039310900100",
            "458b1a",
            "654c891c2550000000",
            "654c8b1c2568000000",
            "654c011c2550000000",
            "654c8b142558000000",
            "654c8b1c2558000000",
            "4531da",
            "654c89142558000000",
            "49bb0a715634127f0000",
            "65ff2425e8080000",
            "4c89d9",
            "49bb00715634127f0000",
            "41ba4e040000",
            "65ff2425a0080000",
            "654c8b142558000000",
            "654c8b1c2568000000",
            "4f8d141a",
            "41bb04000400",
            "65ff142580080000",
            "4f8d141a",
            "e96affffff",
        ],
    );
}

/// The number in the compare takes one byte or four, a block that counts has more before it, and one that nobody compares has nothing.
/// The rules look at each: the start is right behind, at a multiple of 16.
#[test]
fn what_is_before_a_blocks_start() {
    let made = |count: bool, page: Option<u32>| {
        let (mut unit, host) = (Unit::default(), HostCpu { count, ..HostCpu::default() });
        // cmp edi, 5; je +0x10
        generate(host, &Model::ANDROID, &user(), page, &[0x83, 0xff, 5, 0x74, 0x10], &mut unit).expect("a block");
        if !count {
            super::rules::check(&unit, &user());
        }
        unit
    };
    let at = |count, page| {
        let unit = made(count, page);
        assert!(unit.code[..unit.outer.unwrap_or(0) as usize].iter().all(|b| *b == 0xcc));
        (unit.outer, unit.start)
    };
    let short = (Some(8), 32);
    let expect = [(None, 0), short, short, (Some(5), 32), short];
    assert_eq!([None, Some(7), Some(128), Some(129), Some(u32::MAX)].map(|n| at(false, n)), expect);
    assert_eq!([Some(7), Some(129)].map(|n| at(true, n)), [(Some(2), 48), (Some(15), 64)]);
    // What is behind the start is the same code.
    let (with, without) = (made(false, Some(7)), made(false, None));
    let hot = listing(&without.code).iter().take_while(|i| !i.starts_with("0f84")).count();
    assert_eq!(listing(&with.code[32..])[..hot], listing(&without.code)[..hot]);
}

/// A shift by CL leaves every flag alone when CL is 0, whatever the decoder's tables say it writes.
#[test]
fn a_shift_by_cl_needs_the_flags_before_it() {
    // cmp edi, esi; shl eax, cl; je +0x10
    let (unit, _) = block(&user(), &[0x39, 0xf7, 0xd3, 0xe0, 0x74, 0x10]).expect("a block");
    let code = listing(&unit.code);
    let at = |bytes: &str| code.iter().position(|i| i == bytes);
    assert!(at("39f7").is_some() && at("39f7") < at("d3e0"), "{code:#?}");
    // shl eax, 1 writes them all: nobody asks for the compare's.
    let (unit, _) = block(&user(), &[0x39, 0xf7, 0xd1, 0xe0, 0x74, 0x10]).expect("a block");
    assert!(!listing(&unit.code).contains(&"39f7".into()));
}

/// Only an address that isn't a multiple of the size is looked at again, and only a known one that crosses a line has
/// no block.
#[test]
fn a_locked_access_stays_in_a_cache_line() {
    // lock add [rdi], rax: test r10b, 7; jne to: mov r11, r10; and r11d, 63; cmp r11d, 56; ja
    let (unit, _) = block(&user(), &[0xf0, 0x48, 0x01, 0x07]).expect("a block");
    let code = listing(&unit.code);
    let test = code.iter().position(|i| i == "41f6c207").expect("the look");
    assert!(code[test + 1].starts_with("0f85"), "{code:#?}");
    let near = code.iter().position(|i| i == "4183e33f").expect("the closer look");
    assert_eq!((&*code[near - 1], &*code[near + 1]), ("4d89d3", "4183fb38"), "{code:#?}");
    // xchg [rsp + 8], eax, off the kept entry; lock add [rdi], al; add [rdi], rax
    let looks = |source: &[u8]| listing(&block(&user(), source).expect("a block").0.code).iter().any(|i| i.starts_with("41f6c2"));
    assert!(looks(&[0x87, 0x44, 0x24, 8]));
    assert!(!looks(&[0xf0, 0x00, 0x07]) && !looks(&[0x48, 0x01, 0x07]));
    // lock add [address], eax: up to a line's end, and across it. Without the lock it may.
    let at = |lock: &[u8], address: u32| block(&user(), &[lock, &[0x01, 0x04, 0x25], &address.to_le_bytes()].concat()).is_some();
    assert!(at(&[0xf0], 0x103c) && !at(&[0xf0], 0x103d) && at(&[], 0x103d) && !at(&[], 0x1ffd));
}

/// Whether a block asks for the vCPU's requests.
#[test]
fn a_poll_comes_before_a_way_back_or_out_of_the_page() {
    let polls = |pc: u64, source: &[u8]| {
        let key = Key { pc, ..user() };
        let (unit, _) = block(&key, source).expect("a block");
        listing(&unit.code).iter().any(|i| i.contains("2500040000"))
    };
    let pc = 0x7f12_3456_7100;
    // 64 times `inc eax`, and one more: the limit, not a branch, ends the block.
    let long = [0xff, 0xc0].repeat(65);
    assert!(!polls(pc, &long));
    assert!(polls(pc & !4095 | (4096 - 128), &long[..128]));
    // jmp to itself, to the next instruction, back to the block's start
    assert!(polls(pc, &[0xeb, 0xfe]) && !polls(pc, &[0xeb, 0]) && polls(pc, &[0xff, 0xc0, 0xeb, 0xfc]));
}
