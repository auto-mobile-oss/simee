//! Which bytes of a block depend on its virtual address, found by generating it at two, and that [`moved`] makes the one
//! from the other.

use std::collections::BTreeMap;
use std::time::Instant;

use emu_x86dec::{Mode, Model, decode};
use iced_x86::{Decoder, DecoderOptions, Instruction, Mnemonic, Register};

use super::{KERNEL, USER, measure, sweep, vector};
use crate::*;

/// Xorshift: the same blocks and addresses each time.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// A page's address where Linux puts a program, or where it puts libraries.
    fn page(&mut self) -> u64 {
        let any = self.next() >> 8;
        let at = if self.next() & 1 == 0 { 0x5500_0000_0000 + any % (1 << 40) } else { 0x7000_0000_0000 + any % 0xfff_0000_0000 };
        at & !4095
    }
}

/// The same guest code at two addresses, with the numbers of its page there.
struct Case {
    host: HostCpu,
    mode: CodeMode,
    from: u64,
    to: u64,
    pages: [u32; 2],
    source: Vec<u8>,
    /// The instruction it is made for has an address relative to EIP.
    eip: bool,
}

impl Case {
    fn key(&self, pc: u64) -> Key {
        Key { pc, frame: 0x8000, mode: self.mode }
    }

    fn at(&self, n: usize) -> Option<(Unit, Moves)> {
        let (mut unit, mut moves) = (Unit::default(), Moves::default());
        let key = self.key([self.from, self.to][n]);
        generate_movable(self.host, &Model::ANDROID_SHA_AES, &key, Some(self.pages[n]), &self.source, &mut unit, &mut moves).ok()?;
        Some((unit, moves))
    }
}

/// Every instruction the other tests have, between others that differ in what they do to the flags and in how the block ends.
fn cases(mut f: impl FnMut(&Case)) {
    // shl rdx, 3; cmp rax, rcx; sub rcx, rsi; sub rbx, rbp and mov rdx, [rdx]
    let before: [&[u8]; 5] = [&[], &[0x48, 0xc1, 0xe2, 3], &[0x48, 0x39, 0xc8], &[0x48, 0x29, 0xf1], &[0x48, 0x29, 0xeb, 0x48, 0x8b, 0x12]];
    // adc ebx, ebx; hlt. call; jne back; jmp ahead; ret; syscall; jmp [rip + 0x2000]; call [rip + 0x2000]; and nops past a block's limit.
    let after: [&[u8]; 9] = [
        &[0x11, 0xdb, 0xf4],
        &[0xe8, 0, 1, 0, 0],
        &[0x75, 0xf0],
        &[0xe9, 0, 0x20, 0, 0],
        &[0xc3],
        &[0x0f, 0x05],
        &[0xff, 0x25, 0, 0x20, 0, 0],
        &[0xff, 0x15, 0, 0x20, 0, 0],
        &[0x90; 70],
    ];
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    let mut one = |bytes: &[u8]| {
        let Ok(insn) = decode(&Model::ANDROID_SHA_AES, Mode::Bits64, bytes, 0x7f12_3456_7100) else { return };
        let prefix = bytes.iter().take_while(|b| matches!(b, 0x64..=0x67 | 0xf0 | 0xf2 | 0xf3)).any(|b| *b == 0x67);
        let eip = prefix && insn.mem().is_some_and(|m| m.rip_relative);
        let any = random.next();
        let pick = |shift: u32, of: usize| (any >> shift) as usize % of;
        let mut source = [before[pick(0, 5)], &bytes[..insn.len()], after[pick(8, 9)]].concat();
        // Anywhere in the page, and often so near its end that a displacement or the block itself leaves it.
        let offset = if pick(16, 4) == 0 { 4096 - 1 - pick(20, 100) } else { pick(20, 4096) };
        source.truncate(4096 - offset);
        let mode = [USER, USER, USER, KERNEL, CodeMode(KERNEL.0 | CodeMode::USER_PAGES)][pick(34, 5)];
        f(&Case {
            host: HostCpu { tsc: true, count: pick(40, 8) == 0, ..HostCpu::default() },
            mode,
            from: random.page() + offset as u64,
            to: random.page() + offset as u64,
            pages: [[7, 128], [129, 70_000], [70_000, 4_000_000_000]][pick(44, 3)],
            source,
            eip,
        });
    };
    sweep::every(&mut one);
    vector::every(|bytes, _| one(bytes));
    // Displacements of 4 bytes, near and far.
    for near in [0u32, 0xffff_ff00, 0x800, 0x1000, 0x7fff_ffff, 0x8000_0000] {
        let jumps: [&[u8]; 3] = [&[0xe8], &[0xe9], &[0x0f, 0x84]];
        let relative: [&[u8]; 4] = [&[0x48, 0x8b, 0x05], &[0x48, 0x89, 0x05], &[0x48, 0x8d, 0x05], &[0x8d, 0x05]];
        // Known addresses too, but the same wherever the block is.
        let absolute: [&[u8]; 3] = [&[0x48, 0x8b, 0x04, 0x25], &[0x48, 0x89, 0x04, 0x25], &[0x48, 0x8d, 0x04, 0x25]];
        for opcode in jumps.iter().chain(&relative).chain(&absolute) {
            (0..200).for_each(|_| one(&[*opcode, &near.to_le_bytes()].concat()));
        }
    }
}

/// What explains that a field of `i`, `size` bytes, was `old` in the block at the first address and is `new` at the second.
fn rule(c: &Case, i: &Instruction, is_disp: bool, size: usize, old: u64, new: u64) -> Option<What> {
    let by = c.to.wrapping_sub(c.from);
    // What a displacement reaches from the page.
    let near = |address: u64| address.abs_diff(c.from) <= (1 << 31) + 4096;
    if !is_disp {
        return match size {
            8 if near(old) && new == old.wrapping_add(by) => Some(What::Address),
            8 if near(old.wrapping_neg()) && new == old.wrapping_sub(by) => Some(What::Opposite),
            4 if i.mnemonic() == Mnemonic::Mov && new as u32 == (old as u32).wrapping_add(by as u32) => Some(What::Low),
            _ => None,
        };
    }
    if i.memory_segment() == Register::GS && i.memory_base() == Register::None && i.memory_index() == Register::None && size == 4 {
        let (old, new) = (old as usize, new as usize);
        for table in [area::KERNEL_PAGES, area::USER_PAGES] {
            if old == table + area::page_offset(c.from) && new == table + area::page_offset(c.to) {
                return Some(What::PageSlot);
            }
        }
        for table in [area::KERNEL_TLB, area::USER_TLB, area::BOTH_TLB] {
            if (table..table + 512 * 32).contains(&old) {
                let (entry, field) = ((old - table) / 32, (old - table) % 32);
                let moved = (entry + (by >> 12) as usize % 512) % 512;
                return (new == table + moved * 32 + field).then_some(What::Entry);
            }
        }
        return None;
    }
    let own = i.mnemonic() == Mnemonic::Lea && i.op0_register() == Register::ECX && i.memory_base() == Register::RCX;
    let cut = |n: u32| u64::from(if size == 1 { n & 0xff } else { n });
    let numbers = [old, new] == c.pages.map(|n| cut(n.wrapping_neg()));
    match size {
        1 if own && numbers => Some(What::ShortNumber),
        4 if own && numbers => Some(What::Number),
        _ => None,
    }
}

/// The fields in which two blocks differ, and what each belongs to. Panics where there is no rule for a difference.
fn differences(c: &Case, a: &Unit, b: &Unit) -> Vec<(Spot, String)> {
    let mut found = Vec::new();
    let mut both = [a, b].map(|u| Decoder::with_ip(64, &u.code, 0, DecoderOptions::NONE));
    while both[0].can_decode() {
        let [i, j] = both.each_mut().map(|d| d.decode());
        assert_eq!((i.len(), i.code()), (j.len(), j.code()), "another instruction at {:#x} of {:02x?}", i.ip(), c.source);
        let [x, y] = [a, b].map(|u| &u.code[i.ip() as usize..i.next_ip() as usize]);
        if x == y {
            continue;
        }
        let at = both[0].get_constant_offsets(&i);
        let fields = [(true, at.displacement_offset(), at.displacement_size()), (false, at.immediate_offset(), at.immediate_size())];
        let mut rest = [x.to_vec(), y.to_vec()];
        for (is_disp, offset, size) in fields.into_iter().filter(|f| x[f.1..f.1 + f.2] != y[f.1..f.1 + f.2]) {
            let value = |b: &[u8]| b[offset..offset + size].iter().rev().fold(0, |v, b| v << 8 | u64::from(*b));
            let what = rule(c, &i, is_disp, size, value(x), value(y));
            let what =
                what.unwrap_or_else(|| panic!("no rule: {x:02x?} became {y:02x?} from {:#x} to {:#x}: {:02x?}", c.from, c.to, c.source));
            found.push((Spot { at: i.ip() as u32 + offset as u32, what }, format!("{:?} {:?}", i.mnemonic(), i.op0_register())));
            rest.iter_mut().for_each(|r| r[offset..offset + size].fill(0));
        }
        assert_eq!(rest[0], rest[1], "bytes outside a field differ: {:02x?}", c.source);
    }
    found
}

/// Length, points, exits and all bytes but those of a few fields are the same at two addresses, and each field follows a rule.
#[test]
fn what_differs_at_another_address_follows_a_rule() {
    let (mut blocks, mut other_form) = (0, 0);
    let mut seen: BTreeMap<String, u32> = BTreeMap::new();
    cases(|c| {
        let (a, b) = (c.at(0), c.at(1));
        // Relative to EIP, the address falls anywhere in the low 4 GiB, and that decides the form.
        if c.eip {
            other_form += u32::from(a.as_ref().map(|a| a.0.code.len()) != b.as_ref().map(|b| b.0.code.len()));
            return;
        }
        assert_eq!(a.is_some(), b.is_some(), "{:02x?}", c.source);
        let (Some((a, moves)), Some((b, _))) = (a, b) else { return };
        blocks += 1;
        assert_eq!((a.code.len(), a.source_len, a.outer), (b.code.len(), b.source_len, b.outer), "{:02x?}", c.source);
        assert_eq!(a.points, b.points, "{:02x?}", c.source);
        let by = c.to.wrapping_sub(c.from);
        let there: Vec<Exit> = a.exits.iter().map(|e| Exit { target: e.target.wrapping_add(by), ..*e }).collect();
        assert_eq!(there, b.exits, "{:02x?}", c.source);
        for (spot, name) in differences(c, &a, &b) {
            // The generator's own list is right about it, too.
            assert!(moves.spots.contains(&spot), "{spot:?} isn't in {moves:?}: {:02x?}", c.source);
            *seen.entry(format!("{:?}: {name}", spot.what)).or_default() += 1;
        }
    });
    println!("{blocks} blocks; {other_form} relative to EIP have another form\n{seen:#?}");
    assert!(blocks > 50_000 && other_form > 100, "{blocks} blocks, {other_form}");
    for what in [What::Address, What::Opposite, What::Low, What::Entry, What::PageSlot, What::Number, What::ShortNumber] {
        let count: u32 = seen.iter().filter(|(name, _)| name.starts_with(&format!("{what:?}:"))).map(|(_, n)| n).sum();
        assert!(count > 100, "{what:?}: {count}");
    }
}

#[test]
fn a_moved_block_is_the_one_generated_there() {
    let (mut blocks, mut refused) = (0, 0);
    let mut out = Vec::new();
    cases(|c| {
        let Some((a, moves)) = c.at(0) else { return };
        let mut plain = Unit::default();
        generate(c.host, &Model::ANDROID_SHA_AES, &c.key(c.from), Some(c.pages[0]), &c.source, &mut plain).expect("a block");
        assert_eq!(a.code, plain.code, "the list changed the code of {:02x?}", c.source);
        let done = moved(&a.code, &moves, c.from, c.to, c.pages[1], &mut out);
        assert_eq!(done.is_none(), moves.pinned);
        if done.is_none() {
            assert!(c.eip, "{:02x?} doesn't move", c.source);
            refused += 1;
            return;
        }
        let (b, there) = c.at(1).expect("a block there too");
        assert_eq!(out, b.code, "{:02x?} from {:#x} to {:#x}", c.source, c.from, c.to);
        assert_eq!(moves, there);
        blocks += 1;
    });
    println!("{blocks} blocks moved, {refused} refused");
    assert!(blocks > 50_000 && refused > 100, "{blocks} blocks, {refused}");
}

/// The blocks of the host's C library, one after the other, each at an address of its own and at another.
fn library(mut f: impl FnMut(&Key, u64, &[u8]) -> usize) -> Option<()> {
    let file = std::fs::read("/lib/x86_64-linux-gnu/libc.so.6").ok()?;
    let mut random = Random(0x2545_f491_4f6c_dd1d);
    measure::blocks(measure::text(&file), |key, page| {
        let offset = key.pc & 4095;
        let len = f(&Key { pc: random.page() + offset, ..*key }, random.page() + offset, page);
        if len > 0 { len } else { decode(&Model::EVERY, Mode::Bits64, page, key.pc).map_or(1, |i| i.len()) }
    });
    Some(())
}

#[test]
fn blocks_of_a_library_move() {
    let (mut a, mut b, mut moves, mut out) = (Unit::default(), Unit::default(), Moves::default(), Vec::new());
    let (mut blocks, mut refused) = (0, 0);
    let found = library(|key, to, page| {
        let (host, model) = (HostCpu::default(), Model::ANDROID);
        if generate_movable(host, &model, key, Some(70_000), page, &mut a, &mut moves).is_err() {
            return 0;
        }
        generate(host, &model, &Key { pc: to, ..*key }, Some(70_001), page, &mut b).expect("a block there too");
        if moved(&a.code, &moves, key.pc, to, 70_001, &mut out).is_none() {
            refused += 1;
            return a.source_len.into();
        }
        assert_eq!(out, b.code, "from {:#x} to {to:#x}: {:02x?}", key.pc, &page[..a.source_len.into()]);
        assert_eq!((&a.points, a.outer, a.source_len), (&b.points, b.outer, b.source_len));
        blocks += 1;
        a.source_len.into()
    });
    println!("{blocks} blocks moved, {refused} refused");
    assert!(found.is_none() || blocks > 10_000 && refused < 10, "{blocks} blocks, {refused}");
}

/// mov rax, [rip + 0x100]; call the next page
const SOURCE: &[u8] = &[0x48, 0x8b, 0x05, 0, 1, 0, 0, 0xe8, 0, 0x10, 0, 0];

fn made(pc: u64, page: Option<u32>, source: &[u8]) -> Option<(Unit, Moves)> {
    let (mut unit, mut moves) = (Unit::default(), Moves::default());
    let key = Key { pc, ..super::user() };
    generate_movable(HostCpu::default(), &Model::ANDROID, &key, page, source, &mut unit, &mut moves).ok()?;
    Some((unit, moves))
}

fn goes(from: u64, to: u64, pages: [Option<u32>; 2], source: &[u8]) -> bool {
    let (unit, moves) = made(from, pages[0], source).expect("a block");
    let mut out = Vec::new();
    let done = moved(&unit.code, &moves, from, to, pages[1].unwrap_or(0), &mut out);
    if done.is_some() {
        assert_eq!(out, made(to, pages[1], source).expect("a block there too").0.code);
    }
    done.is_some()
}

/// Constants are shorter below 4 GiB and in the kernel's last 2 GiB.
#[test]
fn a_block_stays_out_of_where_constants_are_shorter() {
    const HERE: u64 = 0x5555_5555_5100;
    let length = |pc| made(pc, Some(7), SOURCE).expect("a block").0.code.len();
    let both = |to| [goes(HERE, to, [Some(7); 2], SOURCE), goes(to, HERE, [Some(7); 2], SOURCE)];
    for there in [0x40_0100, 0x9000_0100, 0xffff_ffff_8123_4100] {
        assert_ne!(length(there), length(HERE), "{there:#x}");
        assert_eq!(both(there), [false; 2], "{there:#x}");
    }
    // Where only some displacement would lead there, or to an address that isn't canonical. The first and last pages that do.
    let (first, last) = ((1 << 32) + (1 << 31) + 4096, (1 << 47) - (1 << 31) - 2 * 4096);
    for (there, may) in [(first, true), (first - 4096, false), (last, true), (last + 4096, false)] {
        assert_eq!(both(there + 0x100), [may; 2], "{there:#x}");
    }
    // To the edges with the longest displacements: mov rax, [rip +- 2 GiB], but for what would cross a page; jmp as far
    for source in [
        &[0x48, 0x8b, 0x05, 0, 0xff, 0xff, 0x7f, 0xe9, 0xff, 0xff, 0xff, 0x7f][..],
        &[0x48, 0x8b, 0x05, 0, 1, 0, 0x80, 0xe9, 0, 0, 0, 0x80],
    ] {
        for edge in [first, last] {
            assert!(goes(HERE & !4095, edge, [Some(7); 2], source));
            assert!(goes(HERE | 0xff4, edge | 0xff4, [Some(7); 2], source));
        }
    }
    // Not to another place in the page.
    assert!(!goes(HERE, HERE + 0x1008, [Some(7); 2], SOURCE));
}

/// The page's number is a displacement, which takes one byte up to 128.
#[test]
fn a_page_number_of_another_length_is_refused() {
    let to = 0x7f12_3456_7100;
    let goes = |a, b| goes(0x5555_5555_5100, to, [a, b], SOURCE);
    let length = |page| made(to, Some(page), SOURCE).expect("a block").0.code.len();
    assert_eq!((length(1), length(129)), (length(128), length(u32::MAX - 128)));
    assert_eq!((length(128) + 3, length(u32::MAX)), (length(129), length(128)));
    assert!(goes(Some(1), Some(128)) && goes(Some(129), Some(0x8000_0000)) && goes(Some(7), Some(u32::MAX)) && goes(None, None));
    assert!(!goes(Some(128), Some(129)) && !goes(Some(129), Some(128)) && !goes(Some(129), Some(u32::MAX)));
    assert!(!goes(Some(7), Some(0)) && !goes(Some(129), Some(0)) && !goes(Some(0), Some(7)));
}

/// With a 67 prefix an address relative to RIP is one in the low 4 GiB, whatever the block's.
#[test]
fn a_block_with_an_address_relative_to_eip_is_refused() {
    let (low, high) = (0x5555_0000_1000, 0x5555_9000_1000);
    // nop; mov eax, [eip + 0x100]
    let source = [0x90, 0x67, 0x8b, 0x05, 0, 1, 0, 0];
    // cmp qword ptr gs:[entry], imm32: only for a tag below 2 GiB. The padding before the exits can make up for the length.
    let short = |pc| made(pc, Some(7), &source).expect("a block").0.code.windows(5).any(|w| w == [0x65, 0x48, 0x81, 0x3c, 0x25]);
    assert_eq!((short(low), short(high)), (true, false));
    assert!(!goes(low, high, [Some(7); 2], &source) && !goes(high, low, [Some(7); 2], &source));
    // nop; mov eax, fs:[eip + 0x100]: at one of them the block ends before it.
    let source = [0x90, 0x64, 0x67, 0x8b, 0x05, 0, 1, 0, 0];
    let translated = |pc| made(pc, Some(7), &source).expect("a block").0.source_len;
    assert_eq!((translated(low), translated(high)), (9, 1));
    assert!(!goes(low, high, [Some(7); 2], &source) && !goes(high, low, [Some(7); 2], &source));
    // An absolute address stays. mov eax, [0x12345678]
    assert!(goes(low, high, [Some(7); 2], &[0x8b, 0x04, 0x25, 0x78, 0x56, 0x34, 0x12]));
}

const KINDS: [What; 7] = [What::Address, What::Opposite, What::Low, What::Entry, What::PageSlot, What::Number, What::ShortNumber];

fn size(what: What) -> usize {
    match what {
        What::Address | What::Opposite => 8,
        What::Low | What::Entry | What::PageSlot | What::Number => 4,
        What::ShortNumber => 1,
    }
}

/// Each spot of each block in turn isn't in the list. The comparison with the block that is generated there sees every one, but where the
/// field is the same at both addresses.
#[test]
fn a_spot_that_is_left_out_shows() {
    let (mut seen, mut same) = ([0u32; KINDS.len()], [0u32; KINDS.len()]);
    let mut out = Vec::new();
    cases(|c| {
        let (Some((a, moves)), Some((b, _))) = (c.at(0), c.at(1)) else { return };
        if moves.pinned {
            return;
        }
        for n in 0..moves.spots.len() {
            let mut less = moves.clone();
            let spot = less.spots.remove(n);
            moved(&a.code, &less, c.from, c.to, c.pages[1], &mut out).expect("it moves");
            let field = spot.at as usize..spot.at as usize + size(spot.what);
            let equal = a.code[field.clone()] == b.code[field];
            assert_eq!(out == b.code, equal, "{spot:?} of {:02x?} from {:#x} to {:#x}", c.source, c.from, c.to);
            let kind = KINDS.iter().position(|k| *k == spot.what).expect("a kind");
            (if equal { &mut same } else { &mut seen })[kind] += 1;
        }
    });
    for ((what, seen), same) in KINDS.iter().zip(seen).zip(same) {
        println!("without a spot of kind {what:?}: seen {seen} times, the same anyway {same}");
        assert!(seen > 1000 && same * 50 < seen, "{what:?}: {seen}, {same}");
    }
}

/// The displacement or constant of the host instruction that has a field at `at`.
fn value_at(code: &[u8], at: usize) -> u64 {
    let mut decoder = Decoder::with_ip(64, code, 0, DecoderOptions::NONE);
    let i = decoder.iter().find(|i| (i.ip()..i.next_ip()).contains(&(at as u64))).expect("an instruction");
    if i.memory_base() == Register::None { i.immediate(1) } else { i.memory_displacement64() }
}

/// What [`moved`] refuses because the field has another length: with the value cut to the field, the block would be wrong.
#[test]
fn a_value_forced_into_a_field_of_another_length_is_another() {
    const HERE: u64 = 0x5555_5555_5100;
    const THERE: u64 = 0x7f12_3456_7100;
    let mut out = Vec::new();
    let spot = |moves: &Moves, what: What| moves.spots.iter().find(|s| s.what == what).expect("such a spot").at as usize;

    // A page's number, which the entry from another page adds the opposite of.
    let (unit, moves) = made(HERE, Some(7), SOURCE).expect("a block");
    assert!(moved(&unit.code, &moves, HERE, THERE, 200, &mut out).is_none());
    moved(&unit.code, &moves, HERE, THERE, 100, &mut out).expect("it moves");
    let at = spot(&moves, What::ShortNumber);
    assert_eq!(value_at(&out, at) as u32, 100u32.wrapping_neg());
    out[at] = 200u32.wrapping_neg() as u8;
    assert_eq!(value_at(&out, at) as u32, 56);
    let (there, moves) = made(THERE, Some(200), SOURCE).expect("a block");
    assert_eq!(value_at(&there.code, spot(&moves, What::Number)) as u32, 200u32.wrapping_neg());
    assert_ne!(out, there.code);

    // The address a jump leaves for. jmp 0x100 further
    let source = &[0xe9, 0xfb, 0, 0, 0];
    const LOW: u64 = 0x40_0100;
    let (unit, moves) = made(LOW, Some(7), source).expect("a block");
    assert!(moves.pinned && moved(&unit.code, &moves, LOW, THERE, 7, &mut out).is_none());
    // mov r11d, 0x400200
    let at = unit.code.windows(6).position(|w| w == [0x41, 0xbb, 0, 2, 0x40, 0]).expect("the target") + 2;
    let mut forced = unit.code;
    forced[at..at + 4].copy_from_slice(&(THERE as u32 + 0x100).to_le_bytes());
    assert_eq!(value_at(&forced, at), u64::from(THERE as u32 + 0x100));
    let (there, moves) = made(THERE, Some(7), source).expect("a block");
    // Beside the block's own, which the entry from another page has.
    let addresses = moves.spots.iter().filter(|s| s.what == What::Address).map(|s| value_at(&there.code, s.at as usize));
    assert_eq!(addresses.collect::<Vec<_>>(), [THERE, THERE + 0x100]);
    assert_ne!(forced, there.code);
}

#[test]
#[ignore = "a measurement, on Linux"]
fn speed_move() {
    struct Block {
        from: u64,
        to: Key,
        page: Vec<u8>,
        unit: Unit,
        moves: Moves,
    }
    let (host, model) = (HostCpu::default(), Model::ANDROID);
    let mut all = Vec::new();
    let found = library(|key, to, page| {
        let (mut unit, mut moves) = (Unit::default(), Moves::default());
        if generate_movable(host, &model, key, Some(70_000), page, &mut unit, &mut moves).is_err() {
            return 0;
        }
        let len = usize::from(unit.source_len);
        // What the generator looks at: no more than an instruction past the block.
        let page = page[..page.len().min(len + 15)].to_vec();
        if !moves.pinned {
            all.push(Block { from: key.pc, to: Key { pc: to, ..*key }, page, unit, moves });
        }
        len
    });
    if found.is_none() {
        return println!("no C library");
    }
    let count = |what: What| all.iter().flat_map(|b| &b.moves.spots).filter(|s| s.what == what).count() as f64 / all.len() as f64;
    let kinds = [What::Address, What::Opposite, What::Low, What::Entry, What::PageSlot, What::Number, What::ShortNumber];
    println!(
        "{} blocks of {:.0} host bytes; places a block: {:.2}, {}",
        all.len(),
        all.iter().map(|b| b.unit.code.len()).sum::<usize>() as f64 / all.len() as f64,
        all.iter().map(|b| b.moves.spots.len()).sum::<usize>() as f64 / all.len() as f64,
        kinds.map(|k| format!("{k:?} {:.2}", count(k))).join(", ")
    );
    let best = |blocks: &[Block], mut f: Box<dyn FnMut(&Block) + '_>| {
        let mut least = f64::MAX;
        for _ in 0..9 {
            let start = Instant::now();
            for _ in 0..(20_000 / blocks.len()).max(1) {
                blocks.iter().for_each(&mut f);
            }
            let runs = (20_000 / blocks.len()).max(1) * blocks.len();
            least = least.min(start.elapsed().as_nanos() as f64 / runs as f64);
        }
        least
    };
    for (name, blocks) in [("all of them", &all[..]), ("200, again and again", &all[5000..5200])] {
        let (mut unit, mut moves, mut out) = (Unit::default(), Moves::default(), Vec::new());
        let plain = best(blocks, Box::new(|b| generate(host, &model, &b.to, Some(70_001), &b.page, &mut unit).expect("a block")));
        let listing = best(
            blocks,
            Box::new(|b| generate_movable(host, &model, &b.to, Some(70_001), &b.page, &mut unit, &mut moves).expect("a block")),
        );
        let copy = best(
            blocks,
            Box::new(|b| {
                out.clear();
                out.extend_from_slice(std::hint::black_box(&b.unit.code));
            }),
        );
        let patched = best(blocks, Box::new(|b| moved(&b.unit.code, &b.moves, b.from, b.to.pc, 70_001, &mut out).expect("it moves")));
        // With the exits and points, all that `generate` answers.
        let whole = best(
            blocks,
            Box::new(|b| {
                moved(&b.unit.code, &b.moves, b.from, b.to.pc, 70_001, &mut unit.code).expect("it moves");
                let by = b.to.pc.wrapping_sub(b.from);
                unit.exits.clear();
                unit.exits.extend(b.unit.exits.iter().map(|e| Exit { target: e.target.wrapping_add(by), ..*e }));
                unit.points.clear();
                unit.points.extend_from_slice(&b.unit.points);
                (unit.outer, unit.source_len) = (b.unit.outer, b.unit.source_len);
                std::hint::black_box(&unit);
            }),
        );
        println!(
            "{name}, ns a block: generate {plain:.0}, with the list {listing:.0}; copy {copy:.1}, copy and patch {patched:.1}, and exits and points {whole:.1}"
        );
    }
}
