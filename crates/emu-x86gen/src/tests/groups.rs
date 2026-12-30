//! Which accesses one check stands for, and that the rules hold where most are.

use iced_x86::IcedError;
use iced_x86::code_asm::*;

use super::{block, kernel, user};
use crate::{CodeMode, ExitKind, Key, area};

type Write = fn(&mut CodeAssembler) -> Result<(), IcedError>;

fn assemble(key: &Key, write: impl Fn(&mut CodeAssembler) -> Result<(), IcedError>) -> Vec<u8> {
    let mut a = CodeAssembler::new(64).expect("a size");
    write(&mut a).expect("instructions");
    a.hlt().expect("room");
    a.assemble(key.pc).expect("they fit")
}

#[test]
fn what_is_in_a_group() {
    // How many accesses are covered, and by how many checks.
    let all: [(&str, u64, u64, Write); 25] = [
        ("two off one register", 1, 1, |a| {
            a.mov(rax, qword_ptr(rbx))?;
            a.mov(ecx, dword_ptr(rbx + 8))
        }),
        ("one", 0, 0, |a| a.mov(rax, qword_ptr(rbx))),
        ("far off rsp: each has its own check", 0, 0, |a| {
            a.mov(rax, qword_ptr(rsp - 0x2000))?;
            a.mov(rcx, qword_ptr(rsp - 0x1ff8))
        }),
        ("a look far below rsp doesn't end the stack's group", 1, 1, |a| {
            a.push(rax)?;
            a.test(qword_ptr(rsp - 0x2000), rax)?;
            a.push(rcx)
        }),
        ("the register was written", 0, 0, |a| {
            a.mov(rax, qword_ptr(rbx))?;
            a.inc(rbx)?;
            a.mov(rcx, qword_ptr(rbx))
        }),
        ("by the access itself", 1, 1, |a| {
            a.mov(rax, qword_ptr(rbx))?;
            a.mov(rbx, qword_ptr(rbx + 8))?;
            a.mov(rcx, qword_ptr(rbx))
        }),
        ("a part of it was", 0, 0, |a| {
            a.mov(rax, qword_ptr(rbx))?;
            a.mov(bl, 1)?;
            a.mov(rcx, qword_ptr(rbx))
        }),
        ("one register's old value isn't another's", 0, 0, |a| {
            a.mov(rax, qword_ptr(rbx))?;
            a.mov(rcx, qword_ptr(rsi))
        }),
        ("with an index", 0, 0, |a| {
            a.mov(rax, qword_ptr(rbx + rcx))?;
            a.mov(rdx, qword_ptr(rbx + rcx + 8))
        }),
        ("off a segment", 0, 0, |a| {
            a.mov(rax, qword_ptr(rbx).fs())?;
            a.mov(rdx, qword_ptr(rbx + 8).fs())
        }),
        ("cut to 32 bits", 0, 0, |a| {
            a.mov(rax, qword_ptr(ebx))?;
            a.mov(rdx, qword_ptr(ebx + 8))
        }),
        ("just near enough", 1, 1, |a| {
            a.mov(rax, qword_ptr(rbx - 8))?;
            a.mov(rdx, qword_ptr(rbx + 496))
        }),
        ("too far", 0, 0, |a| {
            a.mov(rax, qword_ptr(rbx - 8))?;
            a.mov(rdx, qword_ptr(rbx + 497))
        }),
        ("two apart, off one register", 2, 2, |a| {
            a.mov(rax, qword_ptr(rbx))?;
            a.mov(rdx, qword_ptr(rbx + 0x1000))?;
            a.mov(rsi, qword_ptr(rbx + 8))?;
            a.mov(rdi, qword_ptr(rbx + 0x1008))
        }),
        ("at the end of what a displacement holds", 0, 0, |a| {
            a.mov(rax, qword_ptr(rbx + i32::MAX))?;
            a.mov(rax, qword_ptr(rbx + i32::MIN))?;
            a.mov(rdx, qword_ptr(rbx + (i32::MAX - 8)))
        }),
        ("a locked one in between", 1, 1, |a| {
            a.mov(rax, qword_ptr(rbx))?;
            a.lock().add(qword_ptr(rbx + 8), rcx)?;
            a.xchg(qword_ptr(rbx + 16), rcx)?;
            a.mov(rdx, qword_ptr(rbx + 24))
        }),
        ("ah to bh", 0, 0, |a| {
            a.mov(ah, byte_ptr(rbx))?;
            a.mov(byte_ptr(rbx + 1), ch)
        }),
        ("another table's", 0, 0, |a| {
            a.mov(rax, qword_ptr(rbx))?;
            a.stac()?;
            a.mov(rcx, qword_ptr(rbx + 8))
        }),
        ("a register that the host keeps in memory", 1, 1, |a| {
            a.mov(rax, qword_ptr(r12))?;
            a.mov(r12, qword_ptr(r12 + 8))
        }),
        ("push and pop", 3, 1, |a| {
            a.push(rax)?;
            a.push(rcx)?;
            a.pop(rdx)?;
            a.pop(rsi)
        }),
        ("rsp's other known moves", 3, 1, |a| {
            a.mov(qword_ptr(rsp), rax)?;
            a.sub(rsp, 0x100)?;
            a.mov(qword_ptr(rsp + 0x80), rax)?;
            a.add(rsp, 0x40)?;
            a.mov(rcx, qword_ptr(rsp + 0x40))?;
            a.lea(rsp, qword_ptr(rsp + 0xc0))?;
            a.mov(rdx, qword_ptr(rsp))
        }),
        // `pop rsp` reads beside the `pop` before it, and what it reads is another base.
        ("rsp from elsewhere", 1, 1, |a| {
            a.push(rax)?;
            a.mov(rsp, rbp)?;
            a.pop(rcx)?;
            a.pop(rsp)?;
            a.pop(rdx)
        }),
        ("a stack access that isn't covered puts another page in the kept entry", 0, 0, |a| {
            a.push(rax)?;
            a.mov(rcx, qword_ptr(rsp + 0x1000))?;
            a.pop(rdx)
        }),
        ("a locked one off rsp ends the group", 1, 1, |a| {
            a.push(rax)?;
            a.lock().add(qword_ptr(rsp + 8), rcx)?;
            a.mov(rdx, qword_ptr(rsp))?;
            a.mov(rsi, qword_ptr(rsp + 8))
        }),
        ("more registers than slots", 4, 4, |a| {
            [rax, rcx, rdx, rbx, rsi, rdi].iter().try_for_each(|r| a.mov(qword_ptr(*r), r8))?;
            [rax, rcx, rdx, rbx, rsi, rdi].iter().try_for_each(|r| a.mov(qword_ptr(*r + 8), r8))
        }),
    ];
    for (name, covered, groups, write) in all {
        for key in [user(), kernel()] {
            // `stac` is an invalid opcode for a program.
            if name == "another table's" && key.mode == user().mode {
                continue;
            }
            let source = assemble(&key, write);
            let (unit, counts) = block(&key, &source).expect("a block");
            assert_eq!((counts.covered, counts.groups), (covered, groups), "{name}");
            let ways = unit.exits.iter().filter(|e| e.kind == ExitKind::Alone).count() as u64;
            assert_eq!(ways, groups, "{name}: a way out for each");
            // The same without groups: nothing but its own page leads there.
            let (unit, counts) = block(&Key { mode: CodeMode(key.mode.0 | CodeMode::ALONE), ..key }, &source).expect("a block");
            assert_eq!((counts.covered, counts.groups, unit.outer), (0, 0, None), "{name}");
            assert!(unit.exits.iter().all(|e| e.kind != ExitKind::Alone), "{name}");
        }
    }
}

/// No block starts a group behind an `sti`, whose next instruction isn't to be left before it is done.
#[test]
fn no_group_begins_behind_sti() {
    let source = assemble(&kernel(), |a| {
        a.sti()?;
        a.mov(rax, qword_ptr(rbx))?;
        a.mov(rcx, qword_ptr(rbx + 8))?;
        a.mov(rdx, qword_ptr(rbx + 16))
    });
    if let Some((unit, counts)) = block(&kernel(), &source) {
        assert_eq!((counts.covered, unit.exits.iter().filter(|e| e.kind == ExitKind::Alone).count()), (0, 0));
    }
}

/// Blocks of accesses off a few registers near each other, with what moves those, reads and makes flags, and calls stubs. `rules::check` follows each
/// difference from the check that made it to the access that uses it.
#[test]
fn random_groups_keep_the_rules() {
    let mut x = 11u64;
    let mut random = move |n: u64| {
        x = x.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
        (x >> 33) % n
    };
    let (mut covered, mut most) = (0, 0);
    for round in 0..20_000 {
        let key = if round % 2 == 0 { user() } else { kernel() };
        let mut source = Vec::new();
        for _ in 0..2 + random(24) {
            let base = [3, 3, 4, 5, 6, 12][random(6) as usize];
            let (low, high) = (base as u8 & 7, u8::from(base > 7));
            let disp = (random(600) as i32 - 60).to_le_bytes();
            let reg = random(8) as u8;
            let modrm = |b: &mut Vec<u8>| {
                b.push(0x80 | reg << 3 | low);
                if low == 4 {
                    b.push(0x24);
                }
                b.extend(disp);
            };
            match random(20) {
                // mov, both ways and of four sizes, add and cmp, movups, xadd, cmpxchg
                0..=10 => {
                    let ops: [&[u8]; 12] = [
                        &[0x8b],
                        &[0x8b],
                        &[0x89],
                        &[0x89],
                        &[0x88],
                        &[0x8a],
                        &[0x01],
                        &[0x3b],
                        &[0x0f, 0x10],
                        &[0x0f, 0x11],
                        &[0x0f, 0xc1],
                        &[0x0f, 0xb1],
                    ];
                    if random(12) == 0 {
                        source.push(0xf0);
                    }
                    source.push(0x40 | (random(2) as u8) << 3 | high);
                    source.extend(ops[random(12) as usize]);
                    modrm(&mut source);
                }
                11 => source.push(0x50 | reg),
                12 => source.push(0x58 | reg),
                // sub rsp, 16; add rsp, 24; add rbx, 8; mov esi, eax
                13 => source.extend([[0x48, 0x83, 0xec, 16], [0x48, 0x83, 0xc4, 24], [0x48, 0x83, 0xc3, 8]][random(3) as usize]),
                14 => source.extend([0x89, 0xc6]),
                // cmp rax, rcx; setb al; adc edx, 1
                15 => source.extend([0x48, 0x39, 0xc8]),
                16 => source.extend([0x0f, 0x92, 0xc0]),
                17 => source.extend([0x83, 0xd2, 1]),
                // rep movsb; fld1
                18 => source.extend([0xf3, 0xa4]),
                _ => source.extend([0xd9, 0xe8]),
            }
        }
        if random(3) == 0 {
            source.push([0xc3, 0xc9][random(2) as usize]);
        }
        source.push(0xf4);
        if let Some((_, counts)) = block(&key, &source) {
            covered += counts.covered;
            most = most.max(counts.groups);
        }
    }
    assert!(covered > 50_000 && most > area::GROUPS as u64, "{covered} covered, {most} groups in a block");
}
