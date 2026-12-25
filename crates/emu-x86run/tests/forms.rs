//! Throwaway: what it would cost if one block of user code served every linear address of its page.
//!
//! Today's form is what `emu_x86gen::generate` emits, untouched. The shared form is made from it: its host code is taken apart, the
//! places that have an address in them are replaced, and it is put together again. So the two differ in nothing else, and taking
//! today's code apart and putting it together without a change has to give the same bytes.
//!
//! `gs:[RUNNING]` has the linear address of the page that runs. A page's slot holds `-(page + spread(number))`: see [`spread`].
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

mod rig;

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use emu_x86cache::{Block, PageId, Patch};
use emu_x86cpu::rflags;
use emu_x86dec::{Mode, Model, decode};
use emu_x86gen::{ExitKind, HostCpu, Key, Point, Unit, area, generate};
use emu_x86math::align_padding;
use rig::*;
use simee_emu_x86run::{CodeMemory, Left};

/// The running page: the last of the generator's own words, which nothing here uses otherwise. In the line of the request word.
const RUNNING: usize = area::SPILL + 40;
/// 64 KiB that only kernel code would use: the shared form's slots, and the control's constants.
const SLOTS: usize = area::KERNEL_JUMPS;
const CONSTANTS: usize = area::KERNEL_PAGES;

/// Where the blocks are translated for, and how far away the same code runs once more.
const BASE: u64 = 0x7f12_3450_0000;
const AWAY: u64 = 0x35_a7b3_1000;
/// Data, from the program's base on.
const DATA: u64 = 0x100_0000;
const DATA_PAGES: u64 = 16;
/// Its pages: rsi's, rdi's (written), the stack's, the table of jump targets, and from 8 on what is reached relative to RIP.
const WRITTEN: u64 = 2;
const STACK: u64 = 4;
const TABLE: u64 = 6;
const NEAR: u64 = 8;
/// Physical page numbers.
const DATA_FRAME: u64 = 100;
const CODE_FRAME: u64 = 1000;
/// The first code page's number. A boot has tens of thousands, so it is one that needs both parts of [`spread`].
const NUMBER: u32 = 70_000;

const RCX: u8 = 1;
const R10: u8 = 10;
const R11: u8 = 11;

// ---- The shared form's choices ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    /// By bits 23:12 of the page, with `pext` (BMI2). 8 bytes each.
    Pext,
    /// The same with `rorx` (BMI2) and `movzx`. 16 bytes each, which is what spares a mask.
    Rorx,
    /// By the block's own number: where that page is in this process. Its place is a constant.
    Number,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Shared {
    /// (i): the exit stores the running page and the entry loads it. (ii) otherwise: r11 has it, and the entry stores it.
    exit_stores: bool,
    slot: Slot,
    /// The check of an access relative to RIP compares pages, since the offset is known, instead of being the general one.
    page_check: bool,
    /// The entry of indirect jumps is in front of the block and falls into it, instead of behind it with a jump.
    entry_in_front: bool,
    /// A control: exits take the running page from a constant in memory, so that nothing chains one to the next.
    unchained: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Form {
    Today,
    /// Today's with 64 bytes behind each block that nothing runs, about what the shared form is longer by: what size alone costs.
    Padded,
    Shared(Shared),
}

const fn shared(exit_stores: bool, slot: Slot) -> Shared {
    Shared { exit_stores, slot, page_check: false, entry_in_front: false, unchained: false }
}

const FORMS: [(&str, Form); 14] = [
    ("today", Form::Today),
    ("today again", Form::Today),
    ("today, 64 bytes more", Form::Padded),
    ("i number", Form::Shared(shared(true, Slot::Number))),
    ("i pext", Form::Shared(shared(true, Slot::Pext))),
    ("i rorx", Form::Shared(shared(true, Slot::Rorx))),
    ("ii number", Form::Shared(shared(false, Slot::Number))),
    ("ii pext", Form::Shared(shared(false, Slot::Pext))),
    ("ii rorx", Form::Shared(shared(false, Slot::Rorx))),
    ("i number, unchained", Form::Shared(Shared { unchained: true, ..shared(true, Slot::Number) })),
    ("ii number, unchained", Form::Shared(Shared { unchained: true, ..shared(false, Slot::Number) })),
    ("ii rorx, unchained", Form::Shared(Shared { unchained: true, ..shared(false, Slot::Rorx) })),
    ("ii number, trimmed", Form::Shared(Shared { page_check: true, entry_in_front: true, ..shared(false, Slot::Number) })),
    ("ii rorx, trimmed", Form::Shared(Shared { page_check: true, entry_in_front: true, ..shared(false, Slot::Rorx) })),
];

/// A page's number in the bits that no user page's address has: 11:0 and 63:47. No two pairs have the same sum with a page.
fn spread(number: u32) -> u64 {
    assert!(number != 0 && number < 1 << 29);
    u64::from(number & 0xfff) | u64::from(number >> 12) << 47
}

fn slot_word(page: u64, number: u32) -> u64 {
    assert!(page & 0xfff == 0 && page < 1 << 47);
    page.wrapping_add(spread(number)).wrapping_neg()
}

fn slot_at(slot: Slot, page: u64, number: u32) -> usize {
    let index = (page >> 12) as usize & 4095;
    match slot {
        Slot::Pext => SLOTS + 8 * index,
        Slot::Rorx => SLOTS + 16 * index,
        Slot::Number => SLOTS + 8 * (number as usize & 4095),
    }
}

// ---- Host instructions, checked against llvm-mc ----

fn gs(opcode: u8, reg: u8, at: usize) -> Vec<u8> {
    let mut b = vec![0x65, 0x48 | reg >> 3 << 2, opcode, (reg & 7) << 3 | 4, 0x25];
    b.extend((at as u32).to_le_bytes());
    b
}

fn load(reg: u8, at: usize) -> Vec<u8> {
    gs(0x8b, reg, at)
}

fn store(at: usize, reg: u8) -> Vec<u8> {
    gs(0x89, reg, at)
}

/// `lea to, [base + disp]`. No base that needs a SIB byte.
fn lea(to: u8, base: u8, disp: i32) -> Vec<u8> {
    assert!(base & 7 != 4 && base & 7 != 5);
    let (mode, bytes) = match i8::try_from(disp) {
        Ok(0) => (0, vec![]),
        Ok(d) => (0x40, vec![d as u8]),
        Err(_) => (0x80, disp.to_le_bytes().to_vec()),
    };
    [vec![0x48 | to >> 3 << 2 | base >> 3, 0x8d, mode | (to & 7) << 3 | base & 7], bytes].concat()
}

fn mov(to: u8, from: u8) -> Vec<u8> {
    vec![0x48 | from >> 3 << 2 | to >> 3, 0x89, 0xc0 | (from & 7) << 3 | to & 7]
}

/// `mov reg, value`, the shortest that leaves the flags, as `Asm::constant` has it.
fn constant(reg: u8, value: u64) -> Vec<u8> {
    if let Ok(v) = u32::try_from(value) {
        let mut b = if reg > 7 { vec![0x41] } else { vec![] };
        b.push(0xb8 | reg & 7);
        b.extend(v.to_le_bytes());
        b
    } else if let Ok(v) = i32::try_from(value as i64) {
        [&[0x48 | reg >> 3, 0xc7, 0xc0 | reg & 7][..], &v.to_le_bytes()].concat()
    } else {
        [&[0x48 | reg >> 3, 0xb8 | reg & 7][..], &value.to_le_bytes()].concat()
    }
}

fn jump_stub(stub: usize) -> Vec<u8> {
    [&[0x65, 0xff, 0x24, 0x25][..], &(stub as u32).to_le_bytes()].concat()
}

fn call_stub(stub: usize) -> Vec<u8> {
    [&[0x65, 0xff, 0x14, 0x25][..], &(stub as u32).to_le_bytes()].concat()
}

/// `mov reg, imm64`, taken apart.
fn long_constant(b: &[u8]) -> Option<(u8, u64)> {
    (b.len() == 10 && b[0] & 0xfe == 0x48 && b[1] & 0xf8 == 0xb8)
        .then(|| (b[1] & 7 | (b[0] & 1) << 3, u64::from_le_bytes(b[2..].try_into().expect("8 bytes"))))
}

// ---- Code taken apart ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum To {
    /// What was at this offset.
    Old(u32),
    New(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reach {
    Short,
    Long,
    /// `jmp`, as short as it can be.
    Fits,
}

#[derive(Clone, Debug)]
enum What {
    Bytes(Vec<u8>),
    Jump(Vec<u8>, To, Reach),
    /// The exit with this number, its displacement aligned.
    Exit(Vec<u8>, usize),
}

#[derive(Clone, Debug)]
struct Line {
    old: Option<u32>,
    label: Option<u32>,
    what: What,
}

impl Line {
    fn new(what: What) -> Line {
        Line { old: None, label: None, what }
    }

    fn bytes(&self) -> &[u8] {
        if let What::Bytes(b) = &self.what { b } else { &[] }
    }
}

fn le(b: &[u8]) -> i32 {
    i32::from_le_bytes(b[..4].try_into().expect("4 bytes"))
}

fn take_apart(unit: &Unit) -> Vec<Line> {
    let mut lines: Vec<Line> = Vec::new();
    let mut at = 0;
    while at < unit.code.len() {
        let rest = &unit.code[at..];
        let len = decode(&Model::ANDROID, Mode::Bits64, rest, 0).unwrap_or_else(|e| panic!("{e:?} at {at} in {:02x?}", unit.code)).len();
        let b = rest[..len].to_vec();
        let mut old = at as u32;
        at += len;
        let to = |d: i32| To::Old((at as i32 + d) as u32);
        let near = |opcode: usize| (b[..opcode].to_vec(), to(le(&b[opcode..])));
        let what = if let Some(n) = unit.exits.iter().position(|e| e.at as usize + 4 == at) {
            if lines.last().is_some_and(|l| matches!(l.bytes(), [0x90] | [0x66, 0x90] | [0x0f, 0x1f, 0x00])) {
                old = lines.pop().and_then(|l| l.old).expect("where it was");
            }
            What::Exit(b[..len - 4].to_vec(), n)
        } else {
            match b[..] {
                [0xe3, d] => What::Jump(vec![0xe3], to(i32::from(d as i8)), Reach::Short),
                [0xeb, d] => What::Jump(vec![0xeb], to(i32::from(d as i8)), if d & 0x80 != 0 { Reach::Fits } else { Reach::Short }),
                [0xe9, ..] => {
                    let (op, to) = near(1);
                    What::Jump(op, to, if le(&b[1..]) < 0 { Reach::Fits } else { Reach::Long })
                }
                [0xe8, ..] => {
                    let (op, to) = near(1);
                    What::Jump(op, to, Reach::Long)
                }
                [0x0f, 0x80..=0x8f, ..] => {
                    let (op, to) = near(2);
                    What::Jump(op, to, Reach::Long)
                }
                _ => What::Bytes(b),
            }
        };
        lines.push(Line { old: Some(old), label: None, what });
    }
    lines
}

struct Together {
    code: Vec<u8>,
    old: HashMap<u32, u32>,
    labels: HashMap<u32, u32>,
    exits: Vec<Option<u32>>,
}

fn put_together(lines: &[Line], exits: usize) -> Together {
    let mut long = vec![false; lines.len()];
    let padding = |at: u32, op: &[u8]| align_padding(at, op.len() as u32) as usize;
    loop {
        let (mut old, mut labels, mut starts) = (HashMap::new(), HashMap::new(), Vec::new());
        let mut at = 0u32;
        for (line, long) in lines.iter().zip(&long) {
            starts.push(at);
            if let Some(o) = line.old {
                old.entry(o).or_insert(at);
            }
            if let Some(l) = line.label {
                labels.insert(l, at);
            }
            at += match &line.what {
                What::Bytes(b) => b.len(),
                What::Jump(op, _, Reach::Short) => op.len() + 1,
                What::Jump(op, _, Reach::Long) => op.len() + 4,
                What::Jump(_, _, Reach::Fits) => 2 + 3 * usize::from(*long),
                What::Exit(op, _) => padding(at, op) + op.len() + 4,
            } as u32;
        }
        let end = at;
        let find = |to: &To| match to {
            To::Old(o) => i64::from(*old.get(o).unwrap_or_else(|| panic!("a jump to {o}, which is gone"))),
            To::New(l) => i64::from(labels[l]),
        };
        let mut grown = false;
        for ((line, start), long) in lines.iter().zip(&starts).zip(&mut long) {
            if let What::Jump(_, to, Reach::Fits) = &line.what
                && !*long
                && i8::try_from(find(to) - i64::from(*start) - 2).is_err()
            {
                (*long, grown) = (true, true);
            }
        }
        if grown {
            continue;
        }
        let mut code: Vec<u8> = Vec::with_capacity(end as usize);
        let mut places = vec![None; exits];
        // An exit leads to its landing, which is found below by its number.
        for (line, long) in lines.iter().zip(&long) {
            let here = code.len() as i64;
            match &line.what {
                What::Bytes(b) => code.extend(b),
                What::Jump(op, to, reach) => {
                    let short = *reach == Reach::Short || *reach == Reach::Fits && !long;
                    let op: &[u8] = if *reach == Reach::Fits { if short { &[0xeb] } else { &[0xe9] } } else { op };
                    code.extend(op);
                    if short {
                        code.push(i8::try_from(find(to) - here - 2).expect("a short jump") as u8);
                    } else {
                        code.extend(((find(to) - here - op.len() as i64 - 4) as i32).to_le_bytes());
                    }
                }
                What::Exit(op, n) => {
                    let nops: &[u8] = match padding(here as u32, op) {
                        0 => &[],
                        1 => &[0x90],
                        2 => &[0x66, 0x90],
                        _ => &[0x0f, 0x1f, 0x00],
                    };
                    code.extend(nops);
                    code.extend(op);
                    places[*n] = Some(code.len() as u32);
                    code.extend([0u8; 4]);
                }
            }
        }
        assert_eq!(code.len(), end as usize);
        return Together { code, old, labels, exits: places };
    }
}

/// Has the exits lead to their landings, as they are emitted.
fn land(t: &mut Together, unit: &Unit) {
    for (e, at) in unit.exits.iter().zip(&t.exits) {
        let landing = (e.at as i32 + 4 + le(&unit.code[e.at as usize..])) as u32;
        let at = at.expect("every exit") as usize;
        let d = t.old[&landing] as i32 - at as i32 - 4;
        t.code[at..at + 4].copy_from_slice(&d.to_le_bytes());
    }
}

// ---- Today's code made the shared form's ----

const TO_START: u32 = 1;
const OUTER: u32 = 2;
const INDIRECT: u32 = 3;
/// Labels of the pieces themselves, and of exits' tails.
const FREE: u32 = 100;

struct Sharing<'a> {
    unit: &'a Unit,
    key: &'a Key,
    number: u32,
    how: Shared,
    /// The addresses that `lea` makes.
    leas: &'a HashSet<u64>,
    base: u64,
    out: Vec<Line>,
    tails: Vec<Line>,
    next_label: u32,
}

fn bytes(b: impl Into<Vec<u8>>) -> What {
    What::Bytes(b.into())
}

fn jrcxz(to: u32) -> What {
    What::Jump(vec![0xe3], To::New(to), Reach::Short)
}

impl Sharing<'_> {
    fn page(&self) -> u64 {
        self.key.pc & !0xfff
    }

    fn offset(&self) -> i32 {
        (self.key.pc & 0xfff) as i32
    }

    fn label(&mut self) -> u32 {
        self.next_label += 1;
        self.next_label
    }

    /// The first of them stands where `old` was.
    fn push(&mut self, old: Option<u32>, whats: impl IntoIterator<Item = What>) {
        let first = self.out.len();
        self.out.extend(whats.into_iter().map(Line::new));
        self.out[first].old = old;
    }

    fn at_label(&mut self, label: u32, what: What) {
        self.out.push(Line { old: None, label: Some(label), what });
    }

    /// Puts the address that was `to` for this block in a register, from a word that has the running page.
    fn relative(&self, reg: u8, from: usize, to: u64) -> Vec<What> {
        let d = i32::try_from(to.wrapping_sub(self.page()) as i64).expect("near");
        let mut all = vec![bytes(load(reg, from))];
        if d != 0 {
            all.push(bytes(lea(reg, reg, d)));
        }
        all
    }

    fn leaving(&self, target: u64) -> Vec<What> {
        let from = if self.how.unchained { CONSTANTS + 8 * ((self.page() - self.base) >> 12) as usize } else { RUNNING };
        let mut all = self.relative(R11, from, target & !0xfff);
        if self.how.exit_stores {
            all.push(bytes(store(RUNNING, R11)));
        }
        all
    }

    /// Where links from other pages arrive. The flags stay as they are.
    fn outer(&mut self) {
        let (same, slot) = (self.label(), self.how.slot);
        self.out.push(Line {
            old: None,
            label: Some(OUTER),
            what: bytes(if self.how.exit_stores { load(R11, RUNNING) } else { store(RUNNING, R11) }),
        });
        self.push(None, [bytes(mov(R10, RCX))]);
        let table = (SLOTS as u32).to_le_bytes();
        let find: Vec<What> = match slot {
            Slot::Pext => vec![
                // mov ecx, 0xfff000; pext ecx, r11d, ecx; mov rcx, gs:[rcx * 8 + SLOTS]
                bytes(constant(RCX, 0xff_f000)),
                bytes([0xc4, 0xe2, 0x22, 0xf5, 0xc9]),
                bytes([&[0x65, 0x48, 0x8b, 0x0c, 0xcd][..], &table].concat()),
            ],
            Slot::Rorx => vec![
                // rorx ecx, r11d, 8; movzx ecx, cx; mov rcx, gs:[rcx + SLOTS]
                bytes([0xc4, 0xc3, 0x7b, 0xf0, 0xcb, 8]),
                bytes([0x0f, 0xb7, 0xc9]),
                bytes([&[0x65, 0x48, 0x8b, 0x89][..], &table].concat()),
            ],
            Slot::Number => vec![bytes(load(RCX, slot_at(slot, 0, self.number)))],
        };
        self.push(None, find);
        self.push(
            None,
            [
                // lea r11, [r11 + rcx]; mov rcx, spread(number); lea rcx, [rcx + r11]
                bytes([0x4d, 0x8d, 0x1c, 0x0b]),
                bytes(constant(RCX, spread(self.number))),
                bytes([0x4a, 0x8d, 0x0c, 0x19]),
                jrcxz(same),
                bytes(mov(RCX, R10)),
                bytes(load(R11, RUNNING)),
            ],
        );
        if self.offset() != 0 {
            self.push(None, [bytes(lea(R11, R11, self.offset()))]);
        }
        self.push(None, [bytes(constant(R10, self.key.mode.0.into())), bytes(jump_stub(area::stub::INDIRECT))]);
        self.at_label(same, bytes(mov(RCX, R10)));
        self.push(None, [What::Jump(vec![0xe9], To::New(TO_START), Reach::Fits)]);
    }

    /// Where `INDIRECT` arrives, with the block's own address in r11.
    fn indirect(&self) -> Vec<What> {
        let mut all = vec![bytes(store(RUNNING, R11))];
        if self.offset() != 0 {
            all.insert(0, bytes(lea(R11, R11, -self.offset())));
        }
        all
    }

    /// Where a call comes back, r11 the address and r10 the mode. `mode_check` is today's `lea ecx, [r10 - mode]`.
    fn returned(&mut self, old: Option<u32>, mode_check: &[u8], exit: usize) {
        let target = self.unit.exits[exit].target;
        let offset = (target & 0xfff) as i32;
        let (mode_is, here, away) = (self.label(), self.label(), self.label());
        self.push(old, [bytes(store(area::SPILL, RCX))]);
        if offset != 0 {
            self.push(None, [bytes(lea(R11, R11, -offset))]);
        }
        self.push(None, [bytes(mode_check), jrcxz(mode_is), What::Jump(vec![0xeb], To::New(away), Reach::Short)]);
        // Is that a page's address?
        if self.how.slot == Slot::Number {
            // Bits 11:0 to 15:4, without BMI: lea ecx, [r11 * 8]; lea ecx, [rcx + rcx]; movzx ecx, cx
            self.at_label(mode_is, bytes([0x42, 0x8d, 0x0c, 0xdd, 0, 0, 0, 0]));
            self.push(None, [bytes([0x8d, 0x0c, 0x09]), bytes([0x0f, 0xb7, 0xc9])]);
        } else {
            // mov ecx, 52; shlx rcx, r11, rcx
            self.at_label(mode_is, bytes(constant(RCX, 52)));
            self.push(None, [bytes([0xc4, 0xc2, 0xf1, 0xf7, 0xcb])]);
        }
        self.push(None, [jrcxz(here)]);
        self.at_label(away, bytes(load(RCX, area::SPILL)));
        if offset != 0 {
            self.push(None, [bytes(lea(R11, R11, offset))]);
        }
        self.push(None, [bytes(jump_stub(area::stub::INDIRECT))]);
        self.at_label(here, bytes(load(RCX, area::SPILL)));
        if self.how.exit_stores {
            self.push(None, [bytes(store(RUNNING, R11))]);
        }
        self.push(None, [What::Exit(vec![0xe9], exit)]);
    }

    /// Today's check of an address relative to RIP, at `i`: `mov r10, page; cmp r10, gs:[tag]; jne slow; mov r10, gs:[host]; access`.
    fn near(&mut self, lines: &[Line], i: usize, page: u64) {
        let (tag, access) = (le(&lines[i + 1].bytes()[5..]) as usize, lines[i + 4].bytes());
        let What::Jump(_, To::Old(slow), Reach::Long) = lines[i + 2].what else { panic!("jne") };
        assert!(lines[i + 3].bytes().starts_with(&[0x65, 0x4c, 0x8b, 0x14, 0x25]));
        // mov reg, [r10 + disp]
        assert!(access[0] & 0xfb == 0x49 && access[1] == 0x8b && access[2] & 7 == 2, "{access:02x?}");
        let offset = match access[2] >> 6 {
            0 => 0,
            1 => i32::from(access[3] as i8),
            _ => le(&access[3..]),
        };
        assert_eq!((tag - area::USER_TLB) as u64, (page >> 12 & 511) * 32, "a read's tag");
        let from = lines.iter().position(|l| l.old == Some(slow)).expect("the way out");
        let word = lines[from..].iter().find(|l| l.bytes().starts_with(&[0x41, 0xbb])).expect("the access word");
        let limit = 4096 - (le(&word.bytes()[2..]) & 0xffff);
        let table =
            |opcode: u8, field: usize| bytes([&[0x65, 0x4d, opcode, 0x93][..], &((area::USER_TLB + field) as u32).to_le_bytes()].concat());
        // mov r11, r10; shr r11, 7; and r11d, 0x3fe0
        let index = [bytes(mov(R11, R10)), bytes([0x49, 0xc1, 0xeb, 7]), bytes([0x41, 0x81, 0xe3, 0xe0, 0x3f, 0, 0])];
        let jump = |c: u8| What::Jump(vec![0x0f, c], To::Old(slow), Reach::Long);
        let old = lines[i].old;
        if self.how.page_check {
            let address = self.relative(R10, RUNNING, page);
            self.push(old, address);
            self.push(None, index);
            self.push(None, [table(0x3b, 0), jump(0x85), table(0x8b, 16)]);
            self.push(lines[i + 4].old, [bytes(access)]);
        } else {
            let address = self.relative(R10, RUNNING, page + offset as u64);
            self.push(old, address);
            self.push(None, index);
            let compare = [&[0x49, 0x81, 0xfa][..], &limit.to_le_bytes()].concat();
            self.push(None, [table(0x33, 0), bytes(compare), jump(0x87), table(0x03, 16)]);
            self.push(lines[i + 4].old, [bytes([access[0], 0x8b, access[2] & 0x3f])]);
        }
    }

    fn all(&mut self, lines: &[Line]) {
        let is = |i: usize, start: &[u8]| lines.get(i).is_some_and(|l| l.bytes().starts_with(start));
        let mut i = 0;
        while i < lines.len() {
            let Line { old, what, .. } = &lines[i];
            let (old, mut len) = (*old, 1);
            if old.is_some() && old == self.unit.outer {
                let back = |l: &Line| matches!(l.what, What::Jump(_, To::Old(0), Reach::Fits));
                len = lines[i..].iter().position(back).expect("the outer entry's end") + 1;
                self.outer();
                if !self.how.entry_in_front {
                    let entry = self.indirect();
                    let first = self.out.len();
                    self.push(None, entry);
                    self.out[first].label = Some(INDIRECT);
                    self.push(None, [What::Jump(vec![0xe9], To::New(TO_START), Reach::Fits)]);
                }
            } else if what_is(what, &store(area::SPILL, RCX)) {
                let n = lines[i..].iter().position(|l| matches!(l.what, What::Exit(..))).expect("the exit behind a call");
                let What::Exit(_, exit) = lines[i + n].what else { unreachable!() };
                len = n + 1;
                self.returned(old, lines[i + 1].bytes(), exit);
            } else if let Some((reg, value)) = long_constant(lines[i].bytes()) {
                if reg == R10 && is(i + 1, &[0x65, 0x4c, 0x3b, 0x14, 0x25]) {
                    self.near(lines, i, value);
                    len = 5;
                } else if reg == R10 {
                    // On the way out of a check, whose answer is a page and an offset: mov r11d, word; call MISS; mov r10, r11
                    assert!(is(i + 1, &[0x41, 0xbb]) && is(i + 2, &call_stub(area::stub::MISS)) && is(i + 3, &mov(R10, R11)));
                    let address = self.relative(R10, RUNNING, value);
                    self.push(old, address);
                    self.push(None, [lines[i + 1].what.clone(), lines[i + 2].what.clone()]);
                    // lea r10, [r10 + r11], which has the offset in it, where the access has none
                    let host = if self.how.page_check { mov(R10, R11) } else { vec![0x4f, 0x8d, 0x14, 0x1a] };
                    self.push(None, [bytes(host)]);
                    len = 4;
                } else if reg == R11 && is(i + 2, &call_stub(area::stub::EXIT)) {
                    let number = le(&lines[i + 1].bytes()[2..]) as usize;
                    // To another page: r11 has the page, or the running page is it already.
                    let offset = (value & 0xfff) as i32;
                    let address = match (self.unit.exits[number].kind, self.how.exit_stores) {
                        (ExitKind::OtherPage, true) => vec![bytes(load(R11, RUNNING)), bytes(lea(R11, R11, offset))],
                        (ExitKind::OtherPage, false) => vec![bytes(lea(R11, R11, offset))],
                        _ => self.relative(R11, RUNNING, value),
                    };
                    self.push(old, address);
                } else if reg == R11 {
                    // A call's push, or the address of an instruction for the interpreter.
                    assert!(is(i + 1, &[0x4d, 0x89, 0x1a]) || is(i + 1, &jump_stub(area::stub::LEAVE)), "{:02x?}", lines[i + 1]);
                    let address = self.relative(R11, RUNNING, value);
                    self.push(old, address);
                } else {
                    assert!(self.leas.contains(&value), "{value:#x} is no lea's");
                    let address = self.relative(reg, RUNNING, value);
                    self.push(old, address);
                }
            } else if let What::Exit(op, number) = what
                && self.unit.exits[*number].kind == ExitKind::OtherPage
            {
                let leaving = self.leaving(self.unit.exits[*number].target);
                if op.len() == 2 {
                    let tail = self.label();
                    self.push(old, [What::Jump(op.clone(), To::New(tail), Reach::Long)]);
                    let first = self.tails.len();
                    self.tails.extend(leaving.into_iter().map(Line::new));
                    self.tails[first].label = Some(tail);
                    self.tails.push(Line::new(What::Exit(vec![0xe9], *number)));
                } else {
                    self.push(old, leaving);
                    self.push(None, [What::Exit(op.clone(), *number)]);
                }
            } else {
                self.out.push(lines[i].clone());
            }
            i += len;
        }
        let tails = std::mem::take(&mut self.tails);
        self.out.extend(tails);
    }
}

fn what_is(what: &What, b: &[u8]) -> bool {
    matches!(what, What::Bytes(x) if x == b)
}

/// A block of either form, ready to be placed.
struct Made {
    code: Vec<u8>,
    exits: Vec<u32>,
    points: Vec<Point>,
    start: u32,
    outer: u32,
    indirect: u32,
}

fn make(form: Form, unit: &Unit, key: &Key, number: u32, leas: &HashSet<u64>, base: u64) -> Made {
    let lines = take_apart(unit);
    let Form::Shared(how) = form else {
        let mut same = put_together(&lines, unit.exits.len());
        land(&mut same, unit);
        assert!(same.code == unit.code, "taken apart and put together:\n{:02x?}\n{:02x?}", unit.code, same.code);
        let exits = unit.exits.iter().map(|e| e.at).collect();
        if form == Form::Padded {
            same.code.extend([0xcc; 64]);
        }
        return Made { code: same.code, exits, points: unit.points.clone(), start: 0, outer: unit.outer.expect("one"), indirect: 0 };
    };
    let mut s = Sharing { unit, key, number, how, leas, base, out: Vec::new(), tails: Vec::new(), next_label: FREE };
    if how.entry_in_front {
        let entry = s.indirect();
        let len: usize = entry.iter().map(|w| if let What::Bytes(b) = w { b.len() } else { 0 }).sum();
        if len < 16 {
            s.push(None, [bytes(vec![0xcc; 16 - len])]);
        }
        let first = s.out.len();
        s.push(None, entry);
        s.out[first].label = Some(INDIRECT);
    }
    // A label may be the old start's too, so it is a line of its own.
    s.at_label(TO_START, bytes(Vec::new()));
    s.all(&lines);
    let mut t = put_together(&s.out, unit.exits.len());
    land(&mut t, unit);
    let points = unit.points.iter().map(|p| Point { host: t.old[&p.host], ..*p }).collect();
    let (start, outer, indirect) = (t.labels[&TO_START], t.labels[&OUTER], t.labels[&INDIRECT]);
    assert!(start % 16 == 0);
    Made { exits: t.exits.iter().map(|e| e.expect("every exit")).collect(), code: t.code, points, start, outer, indirect }
}

// ---- Guest programs, without an address in them ----

#[derive(Clone, Debug, Default)]
struct Program {
    name: &'static str,
    /// Code pages, from the program's base on.
    pages: Vec<Vec<u8>>,
    /// Its blocks in the order they first run, by their distance from the base.
    order: Vec<u64>,
    /// The ones that indirect jumps go to.
    indirect: Vec<u64>,
    table: Vec<u64>,
    leas: Vec<u64>,
    end: u64,
    /// What one turn has, by which its time is divided.
    units: f64,
    counts: Counts,
}

/// A turn's.
#[derive(Clone, Copy, Debug, Default)]
struct Counts {
    blocks: u32,
    near: u32,
    lea: u32,
    calls: u32,
    indirect: u32,
    /// Jumps and calls to another page.
    other: u32,
    /// Conditional branches to another page, all taken.
    branches: u32,
}

impl Program {
    fn new(name: &'static str, pages: usize) -> Program {
        Program { name, pages: vec![vec![0xf4; 4096]; pages], ..Program::default() }
    }

    fn put(&mut self, at: u64, b: &[u8]) -> u64 {
        let (page, offset) = ((at >> 12) as usize, at as usize & 4095);
        while self.pages.len() <= page {
            self.pages.push(vec![0xf4; 4096]);
        }
        let place = &mut self.pages[page][offset..offset + b.len()];
        assert!(place.iter().all(|b| *b == 0xf4), "code on code at {at:#x}");
        place.copy_from_slice(b);
        at + b.len() as u64
    }

    /// An instruction that ends with its distance to `to`.
    fn put_to(&mut self, at: u64, op: &[u8], to: u64) -> u64 {
        let d = to.wrapping_sub(at + op.len() as u64 + 4) as i32;
        self.put(at, &[op, &d.to_le_bytes()].concat())
    }

    /// `sub rbp, 1; je end; jmp start`, and the end: `nop; hlt`.
    fn turn(&mut self, at: u64) {
        let start = self.order[0];
        if self.order.last() != Some(&at) {
            self.order.push(at);
        }
        let at = self.put(at, &[0x48, 0x83, 0xed, 1]);
        let next = at + 6;
        self.put_to(at, &[0x0f, 0x84], next + 16);
        self.order.push(next);
        self.put_to(next, &[0xe9], start);
        self.end = next + 17;
        self.put(next + 16, &[0x90]);
        self.order.push(next + 16);
    }

    /// `jmp [r12 + 8n]`, to `to`.
    fn put_indirect(&mut self, at: u64, to: u64) -> u64 {
        let n = self.table.len() as u32 * 8;
        self.table.push(to);
        self.indirect.push(to);
        self.put(at, &[&[0x41, 0xff, 0xa4, 0x24][..], &n.to_le_bytes()].concat())
    }
}

/// 48 loads relative to RIP, from eight pages, or as many `lea`.
fn relative(name: &'static str, opcode: u8) -> Program {
    let mut p = Program::new(name, 1);
    let mut at = 0x40;
    p.order.push(at);
    for k in 0..48u64 {
        let reg = [0u8, 2, 8, 9, 14, 15, 1][k as usize % 7];
        let to = DATA + (NEAR + k % 8) * 4096 + 64 * k + 8;
        at = p.put_to(at, &[0x48 | reg >> 3 << 2, opcode, (reg & 7) << 3 | 5], to);
        if opcode == 0x8d {
            p.leas.push(to);
        }
    }
    p.turn(at);
    p.units = 48.0;
    p
}

/// 16 calls of a `ret` each, in the caller's page or in four others.
fn calls(name: &'static str, others: u64) -> Program {
    let mut p = Program::new(name, 1);
    let mut at = 0x40;
    for k in 0..16u64 {
        let f = if others == 0 { 0x400 + 32 * k } else { (1 + k % others) * 4096 + 0x400 + 32 * k };
        p.order.extend([at, f]);
        at = p.put_to(at, &[0xe8], f);
        p.put(f, &[0xc3]);
    }
    p.turn(at);
    p.units = 16.0;
    p
}

/// A ring of 16 pages: `jmp`, or `cmp rbx, 5; jb`, which is taken.
fn ring(name: &'static str, conditional: bool) -> Program {
    let mut p = Program::new(name, 16);
    let place = |k: u64| (k % 16) * 4096 + 0x40 + 64 * (k % 16);
    for k in 0..15 {
        let mut at = place(k);
        p.order.push(at);
        if conditional {
            at = p.put(at, &[0x48, 0x83, 0xfb, 5]);
        }
        p.put_to(at, if conditional { &[0x0f, 0x82] } else { &[0xe9] }, place(k + 1));
    }
    p.turn(place(15));
    p.units = 16.0;
    p
}

/// 16 jumps through a table, over four pages.
fn indirect() -> Program {
    let mut p = Program::new("indirect", 4);
    let place = |k: u64| (k % 4) * 4096 + 0x40 + 48 * k;
    for k in 0..15 {
        p.order.push(place(k));
        p.put_indirect(place(k), place(k + 1));
    }
    p.turn(place(15));
    p.units = 16.0;
    p
}

/// splitmix64.
struct Random(u64);

impl Random {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let z = (self.0 ^ self.0 >> 30).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        let z = (z ^ z >> 27).wrapping_mul(0x94d0_49bb_1331_11eb);
        (z ^ z >> 31) % n
    }

    fn shuffle<T>(&mut self, all: &mut [T]) {
        for i in (1..all.len()).rev() {
            all.swap(i, self.below(i as u64 + 1) as usize);
        }
    }
}

/// How often a user block has each, measured to zygote: 874.2 million runs, Xeon 6975P-C, the second boot of API 36.
const RATE_NEAR: f64 = 0.0507;
const RATE_LEA: f64 = 0.0319;
const RATE_CALL: f64 = 0.0587;
const RATE_INDIRECT: f64 = 0.0462;
const RATE_OTHER: f64 = 0.0740;
const RATE_BRANCH: f64 = 0.0774;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    Call { other: bool },
    Return,
    Indirect,
    Other,
    BranchOther,
    BranchSame,
    NotTaken,
    Same,
}

/// Blocks shaped like user code: a few loads, stores and sums, then a branch, in the proportions measured. Each runs once a turn.
fn mix(name: &'static str, blocks: usize, branches: bool, seed: u64) -> Program {
    let mut r = Random(seed);
    let many = |rate: f64| (rate * blocks as f64).round() as usize;
    let calls = many(RATE_CALL);
    // Half of the exits to another page that aren't conditional are calls.
    let away = many(RATE_OTHER) / 2;
    let mut ends = Vec::new();
    ends.extend((0..calls).map(|n| End::Call { other: n < away }));
    ends.extend([End::Return].repeat(calls));
    ends.extend([End::Indirect].repeat(many(RATE_INDIRECT)));
    ends.extend([End::Other].repeat(many(RATE_OTHER) - away));
    ends.extend([End::BranchOther].repeat(if branches { many(RATE_BRANCH) } else { 0 }));
    ends.extend([End::Same].repeat(many(0.05)));
    while ends.len() < blocks {
        ends.push(if ends.len() % 2 == 0 { End::BranchSame } else { End::NotTaken });
    }
    r.shuffle(&mut ends);
    let mut has = vec![(false, false); blocks];
    has[..many(RATE_NEAR)].fill((true, false));
    r.shuffle(&mut has);
    has.iter_mut().filter(|h| !h.0).take(many(RATE_LEA)).for_each(|h| h.1 = true);
    r.shuffle(&mut has);

    // Pieces of 1 KiB, each a function's, in pages picked at random.
    let segments = ends.iter().filter(|e| matches!(e, End::Call { .. } | End::Indirect | End::Other | End::BranchOther)).count();
    let mut free: Vec<u64> = (1..(segments as u64 / 4 * 3 / 2 + 6) * 4).collect();
    r.shuffle(&mut free);
    let mut targets = HashSet::new();
    let mut piece = move |r: &mut Random, from: u64, other: Option<bool>| {
        let i = free.iter().position(|f| other.is_none_or(|o| (f / 4 != from >> 12) == o)).unwrap_or(free.len() - 1);
        let start = free.remove(i) * 1024;
        // Another entry of the jump cache for each, wherever the program is.
        let free = |at: u64| [BASE, BASE + AWAY].map(|b| (b, area::jump_offset(b + at)));
        let at = (start + r.below(64)..).find(|at| free(*at).iter().all(|f| !targets.contains(f))).expect("a place");
        targets.extend(free(at));
        (at, start + 1024)
    };
    let mut p = Program::new(name, 1);
    let (mut at, mut limit) = (0x40, 1024);
    let mut stack: Vec<(u64, u64)> = Vec::new();
    let mut c = Counts::default();
    let mut n = 0;
    while n < ends.len() {
        // What has no place here changes places with a later one, or waits for a jump to a new piece.
        let fits = |e: End, stack: &[(u64, u64)]| match e {
            End::Return => !stack.is_empty(),
            End::Call { .. } => stack.len() < 8 && limit - at > 400,
            End::Same | End::BranchSame | End::NotTaken => limit - at > 400,
            _ => true,
        };
        if !fits(ends[n], &stack) {
            let later = (n + 1..ends.len()).find(|m| fits(ends[*m], &stack));
            match later {
                Some(m) => ends.swap(n, m),
                None => ends.insert(n, End::Other),
            }
        }
        p.order.push(at);
        let (near, address) = has.get(n).copied().unwrap_or_default();
        let to = DATA + (NEAR + r.below(8)) * 4096 + 8 * r.below(500);
        let low = |r: &mut Random| ((r.below(200) * 8) as u32).to_le_bytes();
        let red = |r: &mut Random| (-16 - 8 * r.below(13) as i32) as u8;
        let special = r.below(3);
        let body = 3 + r.below(4);
        for k in 0..body {
            if k == special && near {
                at = p.put_to(at, &[0x4c, 0x8b, 0x35], to); // mov r14, [rip + x]
                at = p.put(at, &[0x4c, 0x01, 0xf0]); // add rax, r14
                c.near += 1;
            }
            if k == special && address {
                at = p.put_to(at, &[0x4c, 0x8d, 0x3d], to); // lea r15, [rip + x]
                p.leas.push(to);
                c.lea += 1;
                if r.below(2) == 0 {
                    at = p.put(at, &[0x49, 0x8b, 0x47, 8]); // mov rax, [r15 + 8]
                }
            }
            let one: Vec<u8> = match r.below(14) {
                0 | 1 => [&[0x48, 0x8b, 0x86][..], &low(&mut r)].concat(), // mov rax, [rsi + d]
                2 => [&[0x48, 0x89, 0x97][..], &low(&mut r)].concat(),     // mov [rdi + d], rdx
                3 | 4 => vec![0x48, 0x8b, 0x4c, 0x24, red(&mut r)],        // mov rcx, [rsp - d]
                5 => vec![0x48, 0x89, 0x44, 0x24, red(&mut r)],            // mov [rsp - d], rax
                6 => vec![0x48, 0x01, 0xc8],                               // add rax, rcx
                7 => vec![0x4c, 0x8d, 0x04, 0x88],                         // lea r8, [rax + rcx * 4]
                8 => vec![0x49, 0x89, 0xc1],                               // mov r9, rax
                9 => vec![0x31, 0xc2],                                     // xor edx, eax
                10 => vec![0x48, 0xc1, 0xe8, 3],                           // shr rax, 3
                11 => vec![0x0f, 0xb6, 0xc8],                              // movzx ecx, al
                12 => [&[0x4c, 0x03, 0xb6][..], &low(&mut r)].concat(),    // add r14, [rsi + d]
                // and edx, 0x3f8; mov r9, [rsi + rdx]
                _ => vec![0x81, 0xe2, 0xf8, 3, 0, 0, 0x4c, 0x8b, 0x0c, 0x16],
            };
            at = p.put(at, &one);
        }
        const COMPARE: [u8; 4] = [0x48, 0x83, 0xfb, 5]; // cmp rbx, 5, which is less
        let gap = 4 + r.below(40);
        match ends[n] {
            End::Call { other } => {
                let (to, end) = piece(&mut r, at, Some(other));
                c.other += u32::from(to >> 12 != at >> 12);
                c.calls += 1;
                at = p.put_to(at, &[0xe8], to);
                stack.push((at, limit));
                (at, limit) = (to, end);
            }
            End::Return => {
                p.put(at, &[0xc3]);
                (at, limit) = stack.pop().expect("a caller");
            }
            End::Indirect => {
                let (to, end) = piece(&mut r, at, None);
                p.put_indirect(at, to);
                c.indirect += 1;
                (at, limit) = (to, end);
            }
            End::Other => {
                let (to, end) = piece(&mut r, at, Some(true));
                p.put_to(at, &[0xe9], to);
                c.other += u32::from(to >> 12 != at >> 12);
                (at, limit) = (to, end);
            }
            End::BranchOther => {
                let (to, end) = piece(&mut r, at, Some(true));
                at = p.put(at, &COMPARE);
                p.put_to(at, &[0x0f, 0x82], to);
                c.branches += u32::from(to >> 12 != at >> 12);
                (at, limit) = (to, end);
            }
            End::BranchSame => {
                at = p.put(at, &COMPARE);
                let after = p.put_to(at, &[0x0f, 0x82], at + 6 + gap);
                at = after + gap;
            }
            End::NotTaken => {
                at = p.put(at, &COMPARE);
                at = p.put_to(at, &[0x0f, 0x87], at + 6 + 200);
            }
            End::Same => {
                let after = p.put_to(at, &[0xe9], at + 5 + gap);
                at = after + gap;
            }
        }
        n += 1;
    }
    assert!(stack.is_empty(), "calls that don't come back");
    c.other += u32::from(at >> 12 != 0);
    p.turn(at);
    c.blocks = p.order.len() as u32 - 1;
    p.units = c.blocks.into();
    p.counts = c;
    p
}

/// What is measured. The mixes are another program for each seed.
fn programs(seed: u64) -> Vec<Program> {
    vec![
        relative("load [rip+x]", 0x8b),
        relative("lea [rip+x]", 0x8d),
        calls("call and return", 0),
        calls("call to another page and return", 4),
        ring("jump to another page", false),
        ring("taken branch to another page", true),
        indirect(),
        mix("mix of 60 blocks", 60, true, seed),
        mix("mix of 250 blocks", 250, true, seed),
        mix("mix of 1000 blocks", 1000, true, seed),
        mix("mix of 60 blocks, no branches away", 60, false, seed),
        mix("mix of 250 blocks, no branches away", 250, false, seed),
        mix("mix of 1000 blocks, no branches away", 1000, false, seed),
    ]
}

// ---- Running them ----

struct Placed {
    form: Form,
    start: u32,
    /// Where `INDIRECT` goes, by the distance from the base.
    entries: Vec<(u64, u32)>,
}

struct Bench {
    rig: Rig,
    poke: Block,
    peek: Block,
}

#[derive(Debug, PartialEq)]
struct Final {
    left: Left,
    gpr: [u64; 16],
    rip: u64,
    flags: u64,
}

impl Bench {
    fn new() -> Bench {
        let mut rig = Rig::with(CodeMemory::new(256 << 20).expect("code memory"));
        let poke = rig.simple(USER, code!("mov gs:[rcx], rax", "call qword ptr gs:[{S}]"; S = area::stub::INTERPRET));
        let peek = rig.simple(USER, code!("mov rax, gs:[rcx]", "call qword ptr gs:[{S}]"; S = area::stub::INTERPRET));
        let mut b = Bench { rig, poke, peek };
        // The first run makes the area forget what it knew of other code.
        b.poke(RUNNING, 0);
        b
    }

    fn poke(&mut self, at: usize, value: u64) {
        let s = self.rig.area.registers_mut();
        (s.gpr[1], s.gpr[0]) = (at as u64, value);
        assert_eq!(self.rig.run(self.poke), Left::Interpret);
    }

    fn peek(&mut self, at: usize) -> u64 {
        self.rig.area.registers_mut().gpr[1] = at as u64;
        assert_eq!(self.rig.run(self.peek), Left::Interpret);
        self.rig.area.registers().gpr[0]
    }

    /// Room for `lines` times 16 bytes that nothing runs.
    fn skip(&mut self, lines: u64) {
        if lines != 0 {
            self.rig.block(key(PC, USER), &vec![0xcc; 16 * lines as usize], vec![]);
        }
    }

    /// Translates a program for `base` and links it. With `gaps`, up to 48 bytes are between two blocks, so that no form has the luck of
    /// one alignment.
    fn place(&mut self, p: &Program, form: Form, base: u64, mut gaps: Option<&mut Random>) -> Placed {
        let host = HostCpu { bmi2: true, tsc: true, count: false };
        let leas: HashSet<u64> = p.leas.iter().map(|l| l + base).collect();
        let mut blocks = HashMap::new();
        let mut exits = Vec::new();
        let mut unit = Unit::default();
        for &pc in &p.order {
            if let Some(r) = &mut gaps {
                self.skip(r.below(4));
            }
            let page = pc >> 12;
            let key = Key { pc: base + pc, frame: (CODE_FRAME + page) << 12, mode: USER };
            let number = NUMBER + page as u32;
            let source = &p.pages[page as usize][pc as usize & 4095..];
            generate(host, &Model::ANDROID, &key, Some(number), source, &mut unit).expect("a block");
            let made = make(form, &unit, &key, number, &leas, base);
            let at = self.rig.block(key, &made.code, made.points).entry;
            assert!(blocks.insert(key.pc, [at + made.start, at + made.outer, at + made.indirect]).is_none(), "twice");
            exits.extend(unit.exits.iter().zip(made.exits).map(|(e, m)| (at + m, e.kind, e.target)));
        }
        for (at, kind, target) in exits {
            if let Some([start, outer, _]) = blocks.get(&target) {
                self.rig.code.patch(Patch { at, to: if kind == ExitKind::OtherPage { *outer } else { *start } });
            }
        }
        let entries = p.indirect.iter().map(|pc| (*pc, blocks[&(base + pc)][2])).collect();
        Placed { form, start: blocks[&(base + p.order[0])][0], entries }
    }

    /// Has everything the vCPU looks in say that the program is at `base` and of this form.
    fn activate(&mut self, p: &Program, placed: &Placed, base: u64) {
        for k in 0..DATA_PAGES {
            self.rig.insert(base + DATA + k * 4096, DATA_FRAME + k, 0, USER_PAGE);
        }
        for (n, to) in p.table.iter().enumerate() {
            put(&self.rig.ram, (DATA_FRAME + TABLE) * 4096 + 8 * n as u64, base + to);
        }
        for k in 0..p.pages.len() as u64 {
            let (va, number) = (base + k * 4096, NUMBER + k as u32);
            let (entry, frame) = USER_PAGE.entry(va, CODE_FRAME + k, 0);
            self.rig.area.set_page(&Key { pc: va, frame, mode: USER }, entry, PageId(number));
            if let Form::Shared(how) = placed.form {
                self.poke(slot_at(how.slot, va, number), slot_word(va, number));
                self.poke(CONSTANTS + 8 * k as usize, va);
            }
        }
        for &(pc, entry) in &placed.entries {
            let block = Block { id: self.poke.id, entry };
            self.rig.area.set_jump(&Key { pc: base + pc, frame: (CODE_FRAME + (pc >> 12)) << 12, mode: USER }, block);
        }
    }

    /// What the runtime does before it enters a program's first block: the running page, and the registers.
    fn registers(&mut self, p: &Program, base: u64, turns: u64, flags: u64) {
        self.poke(RUNNING, base + (p.order[0] & !0xfff));
        let data = base + DATA;
        let s = self.rig.area.registers_mut();
        s.gpr = [
            7,
            11,
            13,
            3,
            data + STACK * 4096 + 0x800,
            turns,
            data,
            data + WRITTEN * 4096,
            17,
            19,
            23,
            29,
            data + TABLE * 4096,
            31,
            37,
            41,
        ];
        s.rflags = rflags::ONE | flags;
    }

    fn go(&mut self, placed: &Placed) -> Left {
        self.rig.run(Block { id: self.poke.id, entry: placed.start })
    }

    /// Runs a program and says how it ended, and with what in its data.
    fn whole(&mut self, p: &Program, placed: &Placed, base: u64, turns: u64, flags: u64) -> (Final, Vec<u8>) {
        for page in 0..DATA_PAGES {
            for word in 0..512 {
                put(&self.rig.ram, (DATA_FRAME + page) * 4096 + word * 8, page << 16 | word);
            }
        }
        self.activate(p, placed, base);
        self.registers(p, base, turns, flags);
        let left = self.go(placed);
        let mut data = vec![0; DATA_PAGES as usize * 4096];
        self.rig.ram.read(DATA_FRAME * 4096, &mut data).expect("in RAM");
        (self.ended(left), data)
    }

    fn ended(&self, left: Left) -> Final {
        let s = self.rig.area.registers();
        Final { left, gpr: s.gpr, rip: s.rip, flags: s.rflags & rflags::ARITHMETIC }
    }
}

fn runs_here(form: Form) -> bool {
    std::arch::is_x86_feature_detected!("bmi2")
        || matches!(form, Form::Today | Form::Padded | Form::Shared(Shared { slot: Slot::Number, .. }))
}

fn forms() -> impl Iterator<Item = (&'static str, Form)> {
    FORMS.into_iter().filter(|(_, f)| runs_here(*f))
}

/// The shared forms that could be used: no controls.
fn real() -> impl Iterator<Item = (&'static str, Shared)> {
    forms().filter_map(|(name, f)| if let Form::Shared(s) = f { (!s.unchained).then_some((name, s)) } else { None })
}

// ---- Do they do the same? ----

/// Every program in every form, at the address it was translated for and, without translating it again, at another.
#[test]
fn every_form_computes_the_same() {
    for p in (1..6).flat_map(|seed| programs(seed).into_iter().skip(if seed == 1 { 0 } else { 7 })) {
        let mut b = Bench::new();
        let today = [BASE, BASE + AWAY].map(|base| b.place(&p, Form::Today, base, None));
        let expected = [0, 1].map(|n| b.whole(&p, &today[n], BASE + AWAY * n as u64, 3, 0));
        for (n, (end, _)) in expected.iter().enumerate() {
            assert_eq!((end.left, end.rip), (Left::Interpret, BASE + AWAY * n as u64 + p.end), "{}", p.name);
        }
        assert_eq!(expected[0].0.gpr[5], 0, "all turns");
        for (name, form) in forms().skip(3) {
            let placed = b.place(&p, form, BASE, None);
            for n in [0, 1, 0] {
                let base = BASE + AWAY * n as u64;
                let got = b.whole(&p, &placed, base, 3, 0);
                assert_eq!(got.0, expected[n].0, "{} as {name} at {base:#x}", p.name);
                assert!(got.1 == expected[n].1, "the memory of {} as {name} at {base:#x}", p.name);
                assert_eq!(b.peek(RUNNING), (base + p.end) & !0xfff, "{} as {name}: the running page", p.name);
            }
        }
    }
}

/// One instruction and what it goes to, then `nop; hlt`.
fn one(name: &'static str) -> Program {
    let mut p = Program::new(name, 3);
    let (at, other) = (0x123, 0x2456);
    p.order.push(at);
    let ends = |p: &mut Program, at: u64| {
        p.put(at, &[0x90]);
        p.order.push(at);
        p.end = at + 1;
    };
    match name {
        "jump" => {
            p.put_to(at, &[0xe9], other);
            ends(&mut p, other);
        }
        "branch" => {
            // jb, to either side
            let next = p.put_to(at, &[0x0f, 0x82], other);
            ends(&mut p, next);
            ends(&mut p, other);
        }
        "call" | "far return" => {
            let next = p.put_to(at, &[0xe8], other);
            p.put(other, &[0xc3]);
            p.order.push(other);
            ends(&mut p, next);
        }
        "indirect" => {
            p.put_indirect(at, other);
            ends(&mut p, other);
        }
        "load" => {
            // mov rcx, [rip + x]
            let next = p.put_to(at, &[0x48, 0x8b, 0x0d], DATA + NEAR * 4096 + 0x208);
            p.put(next, &[0x90]);
            p.end = next + 1;
        }
        _ => {
            let to = DATA + NEAR * 4096 + 0x208;
            p.leas.push(to);
            let next = p.put_to(at, &[0x48, 0x8d, 0x0d], to);
            p.put(next, &[0x90]);
            p.end = next + 1;
        }
    }
    p
}

/// CF, PF, AF, ZF, SF and OF.
fn all_flags() -> impl Iterator<Item = u64> {
    (0..64u64).map(|n| n & 1 | (n >> 1 & 1) << 2 | (n >> 2 & 1) << 4 | (n >> 3 & 1) << 6 | (n >> 4 & 1) << 7 | (n >> 5) << 11)
}

#[test]
fn every_form_keeps_all_flags() {
    assert_eq!(all_flags().fold(0, |a, f| a | f), rflags::ARITHMETIC);
    for name in ["jump", "branch", "call", "indirect", "load", "lea"] {
        let p = one(name);
        let mut b = Bench::new();
        let today = b.place(&p, Form::Today, BASE, None);
        for (form_name, form) in forms().skip(3) {
            let placed = b.place(&p, form, BASE, None);
            for flags in all_flags() {
                let expected = b.whole(&p, &today, BASE, 1, flags);
                assert_eq!((expected.0.flags, expected.0.left), (flags, Left::Interpret), "{name} today");
                assert_eq!(b.whole(&p, &placed, BASE, 1, flags), expected, "{name} as {form_name} with {flags:#x}");
            }
        }
    }
}

/// The entry for links from another page, with every slot that isn't its own.
#[test]
fn the_entry_refuses_a_wrong_page_and_a_wrong_number() {
    let p = one("jump");
    let (target, number) = (BASE + 0x2456, NUMBER + 2);
    let page = target & !0xfff;
    for (name, how) in real() {
        let mut b = Bench::new();
        let placed = b.place(&p, Form::Shared(how), BASE, None);
        let run = |b: &mut Bench, base: u64, word: u64, flags: u64| {
            b.activate(&p, &placed, base);
            b.poke(slot_at(how.slot, base + 0x2000, number), word);
            b.registers(&p, base, 1, flags);
            let left = b.go(&placed);
            b.ended(left)
        };
        // Pages that share its slot, its neighbors, one bit apart.
        let pages = (12..47).map(|n| page ^ 1 << n).chain([page + 4096, page - 4096, page + (4096 << 12), page + (512 << 12)]);
        let numbers = (0..29).map(|n| number ^ 1 << n).chain([number + 1, number - 1, number + 4096, number - 4096, 1]);
        let words = pages.map(|w| slot_word(w, number)).chain(numbers.map(|n| slot_word(page, n))).chain([0, u64::MAX, 1]);
        for word in words {
            for flags in [0, rflags::ARITHMETIC, rflags::CF | rflags::ZF, rflags::OF] {
                let got = run(&mut b, BASE, word, flags);
                assert_eq!(
                    (got.left, got.rip, got.flags, got.gpr[1]),
                    (Left::NoBlock { from: None }, target, flags, 11),
                    "{name}: {word:#x}"
                );
            }
        }
        let good = slot_word(page, number);
        assert_eq!(run(&mut b, BASE, good, 0).left, Left::Interpret, "{name}: its own");
        // The same number, but the program runs where another page has that slot.
        for base in [BASE + (4096 << 12), BASE - (1 << 40), BASE + 4096] {
            let got = run(&mut b, base, good, rflags::ARITHMETIC);
            let expect = (Left::NoBlock { from: None }, base + 0x2456, rflags::ARITHMETIC, 11);
            assert_eq!((got.left, got.rip, got.flags, got.gpr[1]), expect, "{name} at {base:#x}");
        }
    }
}

/// A callee that goes back to somewhere else.
#[test]
fn a_return_to_another_address_is_refused() {
    for distance in [1i32, 2, 15, 16, 4095, 4096, -4096, -1, 4097, 1 << 24, 1 << 30, -(1 << 24)] {
        let mut p = one("far return");
        // add qword ptr [rsp], distance; ret
        p.pages[2][0x456] = 0xf4;
        p.put(0x2456, &[&[0x48, 0x81, 0x04, 0x24][..], &distance.to_le_bytes(), &[0xc3]].concat());
        let next = BASE + 0x128;
        let mut b = Bench::new();
        for (name, form) in forms().skip(1) {
            let placed = b.place(&p, form, BASE, None);
            let (got, _) = b.whole(&p, &placed, BASE, 1, 0);
            assert_eq!(
                (got.left, got.rip),
                (Left::NoBlock { from: None }, next.wrapping_add_signed(distance.into())),
                "{name}, {distance}"
            );
            // A slot that would let the wrong sum through: it isn't asked before the offset in the page was right.
            if let Form::Shared(how) = form
                && distance.unsigned_abs() < 4096
            {
                b.activate(&p, &placed, BASE);
                let slot = slot_at(how.slot, BASE, NUMBER);
                b.poke(slot, (BASE.wrapping_add_signed(distance.into()) + spread(NUMBER)).wrapping_neg());
                b.registers(&p, BASE, 1, 0);
                let left = b.go(&placed);
                let got = b.ended(left);
                assert_eq!(
                    (got.left, got.rip),
                    (Left::NoBlock { from: None }, next.wrapping_add_signed(distance.into())),
                    "{name}, {distance}"
                );
            }
        }
    }
}

/// An exit without a link asks for the right address, and an access without its page for the right page.
#[test]
fn what_is_not_there_is_asked_for_by_its_address() {
    let mut b = Bench::new();
    for (name, form) in forms().skip(1) {
        for away in [0, AWAY] {
            if matches!(form, Form::Today | Form::Padded) && away != 0 {
                continue;
            }
            let base = BASE + away;
            for kind in ["jump", "call", "branch"] {
                let mut p = one(kind);
                p.order.truncate(1);
                let placed = b.place(&p, form, BASE, None);
                let (got, _) = b.whole(&p, &placed, base, 1, rflags::CF);
                assert!(matches!(got.left, Left::NoBlock { from: Some(_) }));
                assert_eq!((got.rip, got.flags), (base + 0x2456, rflags::CF), "{kind} as {name}");
            }
            let p = one("load");
            let placed = b.place(&p, form, BASE, None);
            b.activate(&p, &placed, base);
            let va = base + DATA + NEAR * 4096 + 0x208;
            b.rig.area.flush(emu_x86walk::tlb::Flush::Page { va, pcid: 0 });
            // Another page in the same entry.
            b.rig.insert(va + (512 << 12), 50, 0, USER_PAGE);
            b.registers(&p, base, 1, rflags::CF);
            let left = b.go(&placed);
            assert!(matches!(left, Left::Miss { va: at, .. } if at == va), "{name}: {left:x?}");
            // The points here say where the block was translated for. A runtime would add the running page.
            assert_eq!(b.ended(left).rip, BASE + 0x123);
            b.rig.insert(va, 51, 0, USER_PAGE);
            assert_eq!(b.rig.resume(), Some(Left::Interpret));
            let got = b.ended(Left::Interpret);
            assert_eq!((got.gpr[1], got.flags, got.rip), (51 << 16 | 0x41, rflags::CF, base + p.end), "{name}");
        }
    }
}

// ---- What do they cost? ----

/// Nanoseconds of one cycle: a chain of dependent adds.
fn cycle() -> f64 {
    let start = Instant::now();
    // SAFETY: registers only.
    unsafe {
        std::arch::asm!("2:", ".rept 100", "add rax, rdx", ".endr", "dec rcx", "jnz 2b",
             inout("rcx") 10_000u64 => _, inout("rax") 0u64 => _, in("rdx") 1u64);
    }
    start.elapsed().as_nanos() as f64 / 1_000_000.0
}

fn sorted(mut all: Vec<f64>) -> Vec<f64> {
    all.sort_by(f64::total_cmp);
    all
}

fn median(all: Vec<f64>) -> f64 {
    let all = sorted(all);
    all[all.len() / 2]
}

/// Where the code is matters more than anything else that is random here, so each form is measured in many places, a few times in each.
const PLACEMENTS: usize = 31;
const ROUNDS: usize = 3;

/// What a form costs more than today's: the median and the mean over the placements.
#[derive(Clone, Copy, Debug)]
struct More {
    median: f64,
    mean: f64,
}

#[test]
#[ignore = "a measurement"]
fn speed_of_forms() {
    let forms: Vec<(&str, Form)> = forms().collect();
    println!("FORMS\tCPU\t{}\t{:.3} ns a cycle", cpu_name(), cycle());
    println!("FORMS\tcycles for each unit; {PLACEMENTS} placements of {ROUNDS} rounds, each with another program for the mixes");
    println!("FORMS\tdifference: of samples taken in the same round, their median in each placement");
    let programs: Vec<Vec<Program>> = (1..=PLACEMENTS as u64).map(programs).collect();
    let mut more: HashMap<(&str, &str), More> = HashMap::new();
    for which in 0..programs[0].len() {
        let mut b = Bench::new();
        let mut r = Random(which as u64);
        // By form.
        let mut samples = vec![vec![]; forms.len()];
        let mut differences = vec![vec![]; forms.len()];
        let mut size = vec![0f64; forms.len()];
        for p in programs.iter().map(|p| &p[which]) {
            let mix = p.counts.blocks != 0;
            let placed: Vec<Placed> = forms
                .iter()
                .enumerate()
                .map(|(n, (_, f))| {
                    let shift = r.below(256);
                    b.skip(shift);
                    let before = b.rig.code_len();
                    let placed = b.place(p, *f, BASE, if mix { None } else { Some(&mut r) });
                    size[n] += f64::from(b.rig.code_len() - before) / PLACEMENTS as f64 / p.units;
                    placed
                })
                .collect();
            let turns = (200_000.0 / p.units) as u64;
            let mut here = vec![vec![]; forms.len()];
            for round in 0..=ROUNDS {
                for n in 0..forms.len() {
                    let n = (n + round * 5) % forms.len();
                    b.activate(p, &placed[n], BASE);
                    b.registers(p, BASE, turns / 10 + 1, 0);
                    assert_eq!(b.go(&placed[n]), Left::Interpret);
                    b.registers(p, BASE, turns, 0);
                    let before = cycle();
                    let start = Instant::now();
                    let left = b.go(&placed[n]);
                    let time = start.elapsed().as_nanos() as f64;
                    let cycle = (before + cycle()) / 2.0;
                    assert_eq!(left, Left::Interpret);
                    if round > 0 {
                        here[n].push(time / cycle / (turns as f64 * p.units));
                    }
                }
            }
            for n in 0..forms.len() {
                differences[n].push(median(here[n].iter().zip(&here[0]).map(|(a, b)| a - b).collect()));
                samples[n].extend(&here[n]);
            }
        }
        let name = programs[0][which].name;
        println!("FORMS\t");
        println!("FORMS\t{name}");
        println!("FORMS\tform\tmedian\tmin\tmax\tdifference: median\tquartiles\t\tmean\tits standard error\thost bytes a unit");
        for (n, (form, _)) in forms.iter().enumerate() {
            let (all, d) = (sorted(samples[n].clone()), sorted(differences[n].clone()));
            let count = d.len() as f64;
            let mean = d.iter().sum::<f64>() / count;
            let error = (d.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (count - 1.0) / count).sqrt();
            let this = More { median: d[d.len() / 2], mean };
            println!(
                "FORMS\t{form}\t{:.2}\t{:.2}\t{:.2}\t{:+.2}\t{:+.2}\t{:+.2}\t{mean:+.2}\t{error:.2}\t{:.0}",
                all[all.len() / 2],
                all[0],
                all[all.len() - 1],
                this.median,
                d[d.len() / 4],
                d[d.len() * 3 / 4],
                size[n]
            );
            more.insert((name, *form), this);
        }
    }
    for (what, of) in [("medians", (|m: More| m.median) as fn(More) -> f64), ("means", |m: More| m.mean)] {
        println!("FORMS\t");
        println!("FORMS\tfor each user block, from the pairs' {what}: near, lea, call and return, indirect, other: sum, + branches = most");
        for (name, _) in &forms[1..] {
            let d = |program: &'static str| of(more[&(program, *name)]);
            let terms = [
                RATE_NEAR * d("load [rip+x]"),
                RATE_LEA * d("lea [rip+x]"),
                RATE_CALL * d("call and return"),
                RATE_INDIRECT * d("indirect"),
                RATE_OTHER * d("jump to another page"),
            ];
            let (none, branches) = (terms.iter().sum::<f64>(), RATE_BRANCH * d("taken branch to another page"));
            println!("FORMS\t{name}\t{terms:.3?}\t{none:.3}\t{branches:+.3}\t{:.3}", none + branches);
        }
    }
    println!("FORMS\t");
    println!("FORMS\tfor each block of a mix: measured, median and mean, and what the pairs' say for its own counts");
    for which in 7..programs[0].len() {
        let count = |f: fn(&Counts) -> u32| {
            programs.iter().map(|p| f64::from(f(&p[which].counts)) / f64::from(p[which].counts.blocks)).sum::<f64>() / PLACEMENTS as f64
        };
        let counts =
            [count(|c| c.near), count(|c| c.lea), count(|c| c.calls), count(|c| c.indirect), count(|c| c.other), count(|c| c.branches)];
        let name = programs[0][which].name;
        println!("FORMS\t{name}: {counts:.4?}");
        for (form, _) in &forms[1..] {
            let pairs =
                ["load [rip+x]", "lea [rip+x]", "call and return", "indirect", "jump to another page", "taken branch to another page"];
            let sum = |of: fn(More) -> f64| pairs.iter().zip(counts).map(|(p, c)| c * of(more[&(*p, *form)])).sum::<f64>();
            let m = more[&(name, *form)];
            println!("FORMS\t{name}\t{form}\t{:+.3}\t{:+.3}\t{:+.3}\t{:+.3}", m.median, m.mean, sum(|m| m.median), sum(|m| m.mean));
        }
    }
}
