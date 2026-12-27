use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use emu_hvf::GuestRam;
use emu_lapic::{BASE_ADDRESS, BASE_BSP, BASE_ENABLE, BASE_X2APIC, Lapic};
use emu_x86cpu::{Event, Segment, cr4, efer, seg};
use emu_x86interp::deliver;
use emu_x86walk::tlb::{self, answers, entry};
use emu_x86walk::{ACCESSED, DIRTY, NO_EXECUTE, PAGE_SIZE, PRESENT, Size, USER, WRITABLE, offset_mask};

use super::*;
use crate::{Clock, Message};

/// Remembers what reached it, and answers reads with the address.
#[derive(Default)]
pub(crate) struct Devices(Mutex<Vec<(char, u64, Vec<u8>)>>);

impl Devices {
    fn seen(&self) -> Vec<(char, u64, Vec<u8>)> {
        std::mem::take(&mut self.0.lock().expect("no panic"))
    }
    fn note(&self, what: char, at: u64, bytes: &[u8]) {
        self.0.lock().expect("no panic").push((what, at, bytes.to_vec()));
    }
}

impl Board for Devices {
    fn mmio_read(&self, _: usize, at: u64, into: &mut [u8]) {
        self.note('r', at, into);
        into.copy_from_slice(&at.to_le_bytes()[..into.len()]);
    }
    fn mmio_write(&self, _: usize, at: u64, from: &[u8]) {
        self.note('w', at, from);
    }
    fn port_read(&self, _: usize, port: u16, into: &mut [u8]) {
        self.note('i', port.into(), into);
    }
    fn port_write(&self, _: usize, port: u16, from: &[u8]) {
        self.note('o', port.into(), from);
    }
    fn eoi(&self, vector: u8) {
        self.note('e', vector.into(), &[]);
    }
}

struct Hand(AtomicU64);

impl Clock for Hand {
    fn now(&self) -> Option<u64> {
        Some(self.0.load(Ordering::SeqCst))
    }
}

pub(crate) struct Rig {
    pub inner: Inner,
    pub devices: Devices,
    clock: Arc<Hand>,
}

pub const ROOT: u64 = 0x1000;
/// The page table of the first 2 MiB.
pub(crate) const TABLE: u64 = 0x4000;
const ALL: u64 = PRESENT | WRITABLE | USER;

impl Rig {
    /// 1 MiB of RAM. The tables map the first 2 MiB of addresses to themselves, 3 GiB to 4 GiB as well with 2 MiB pages of
    /// one table, and leave the rest out.
    pub fn new(cpus: usize) -> Rig {
        let ram = Arc::new(GuestRam::new(0, 1 << 20).expect("RAM"));
        let clock = Arc::new(Hand(AtomicU64::new(1000)));
        let inner = Inner::new(cpus, ram, CpuModel::android(40, Some(1_000_000_000)), clock.clone());
        let r = Rig { inner, devices: Devices::default(), clock };
        r.word(ROOT, 0x2000 | ALL);
        r.word(0x2000, 0x3000 | ALL);
        r.word(0x2000 + 3 * 8, 0x5000 | ALL);
        r.word(0x3000, TABLE | ALL);
        for i in 0..512 {
            r.word(TABLE + i * 8, i << 12 | ALL);
            r.word(0x5000 + i * 8, (0xc000_0000 + (i << 21)) | ALL | PAGE_SIZE);
        }
        r
    }

    fn word(&self, at: u64, value: u64) {
        assert!(self.inner.memory.write(at, &value.to_le_bytes()));
    }

    fn peek(&self, at: u64) -> u64 {
        let mut word = [0; 8];
        assert!(self.inner.memory.read(at, &mut word));
        u64::from_le_bytes(word)
    }

    fn bus(&self, cpu: usize) -> Bus<'_> {
        Bus::new(&self.inner, cpu, &self.devices, Irq::new(Lapic::new(cpu as u32, cpu == 0)))
    }
}

pub(crate) fn kernel() -> CpuState {
    let mut s = CpuState::reset(true);
    s.cr0 = cr0::PE | cr0::PG | cr0::WP;
    s.cr3 = ROOT;
    s.cr4 = cr4::PAE | cr4::PGE;
    s.msr.efer = efer::LME | efer::LMA | efer::NXE;
    s.seg[seg::CS] = Segment { selector: 8, attrs: 0xa09b, limit: u32::MAX, base: 0 };
    s
}

fn read(b: &mut Bus<'_>, s: &CpuState, at: u64) -> Result<u64, Exception> {
    let mut word = [0; 8];
    b.read(s, at, By::Supervisor, &mut word).map(|()| u64::from_le_bytes(word))
}

/// The slow table keeps every entry until an instruction drops it, so whatever the fast one answers has to be there.
#[test]
fn the_tlb_never_answers_what_a_flush_dropped() {
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut random = move |n: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 20) % n
    };
    let (mut fast, mut slow, mut hits) = (Tlb::new(), Vec::new(), 0);
    for step in 0..400_000u64 {
        // A few pages, some of which are pieces of one large one, and some that share a slot.
        let va = [0, 0x40_0000, 0x8000_0000, 0xffff_8000_0000_0000][random(4) as usize]
            + (random(3) << 21)
            + (random(4) << 12)
            + (random(2) << 30);
        let pcid = random(3) as u16;
        match random(72) {
            0 => {
                let what = match random(12) {
                    0 => Flush::All,
                    1 => Flush::NotGlobal,
                    2 | 3 => Flush::Pcid(pcid),
                    4..=6 => Flush::PageNotGlobal { va, pcid },
                    7 => Flush::Nothing,
                    _ => Flush::Page { va, pcid },
                };
                fast.flush(what);
                tlb::flush(&mut slow, what);
                slow.retain(Option::is_some);
            }
            1..=24 => {
                let size = [Size::Small, Size::Small, Size::Large, Size::Huge][random(4) as usize];
                let frame = (step << 12) & !offset_mask(size);
                let page = Page { frame, size, writable: true, user: false, no_execute: false, global: random(4) == 0, dirty: true };
                fast.insert(va, pcid, page);
                slow.push(Some(entry(va, pcid, page)));
                assert_eq!(fast.find(va, pcid), Some(page));
            }
            _ => {
                if let Some(page) = fast.find(va, pcid) {
                    hits += 1;
                    let known = |e: &tlb::Entry| answers(*e, va, pcid) && e.page == page;
                    assert!(slow.iter().flatten().any(known), "step {step}: {va:#x} under {pcid} gave {page:x?}");
                }
            }
        }
    }
    assert!(hits > 10_000, "{hits}");
}

#[test]
fn a_walk_sets_the_bits_and_an_entry_stays_until_its_flush() {
    let r = Rig::new(1);
    let (mut b, s) = (r.bus(0), kernel());
    r.word(0x8_0000, 0x1111);
    r.word(0x8_1000, 0x2222);
    let pte = TABLE + 0x80 * 8;
    assert_eq!(read(&mut b, &s, 0x8_0000), Ok(0x1111));
    assert_eq!(r.peek(pte) & (DIRTY | ACCESSED), ACCESSED);
    b.write(&s, 0x8_0008, By::Supervisor, &[7]).expect("writable");
    assert_eq!((r.peek(0x8_0008), r.peek(pte) & DIRTY), (7, DIRTY), "the first write walks again");
    let walks = b.counters.walks;
    b.write(&s, 0x8_0008, By::Supervisor, &[8]).expect("writable");
    assert_eq!(b.counters.walks, walks, "cached");
    r.word(pte, 0x8_1000 | ALL);
    assert_eq!(read(&mut b, &s, 0x8_0000), Ok(0x1111), "as a CPU would");
    b.flush(&s, tlb::invlpg(0x8_0000, 0));
    assert_eq!(read(&mut b, &s, 0x8_0000), Ok(0x2222));
}

/// Whatever a shortcut finds, a walk from the root finds in the same tables, with nothing to write.
#[test]
fn a_shortcut_finds_what_the_walk_does() {
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut random = move |n: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 20) % n
    };
    let r = Rig::new(1);
    let memory: &Memory = &r.inner.memory;
    let mut b = r.bus(0);
    let (mut found, mut left) = (0, 0);
    // Three tables of the last level, for two addresses 2 MiB apart in each of two trees.
    let leaves = [0x6000u64, 0x7000, 0x8000];
    for step in 0..200_000u64 {
        let tree = random(2);
        let (root, directory) = (0x1_0000 + tree * 0x1_0000, 0x1_2000 + tree * 0x1_0000);
        let mut s = kernel();
        s.cr3 = root;
        if random(20) == 0 {
            s.msr.efer &= !efer::NXE;
        }
        s.cr0 ^= if random(8) == 0 { cr0::WP } else { 0 };
        // The directories are 128 apart from the second on, so they share a slot of the shortcuts.
        let (which, page) = ([0, 1, 64][random(3) as usize], random(4));
        let va = which << 21 | page << 12;
        // Every entry there is.
        let all = || -> Vec<u64> {
            let leaves = leaves.iter().flat_map(|table| (0..4).map(move |i| table + i * 8));
            let directory = [0, 1, 64].map(|i| directory + i * 8);
            leaves.chain(directory).chain([root, root + 0x1000]).map(|at| r.peek(at)).collect()
        };
        let bits = |random: &mut dyn FnMut(u64) -> u64| {
            let ones = [PRESENT, WRITABLE, USER, ACCESSED, DIRTY].map(|bit| if random(8) == 0 { 0 } else { bit });
            ones.iter().sum::<u64>() | if random(16) == 0 { NO_EXECUTE } else { 0 } | if random(40) == 0 { 1 << 51 } else { 0 }
        };
        match random(12) {
            // The last level takes effect at once: nothing of it is kept.
            0..=2 => r.word(leaves[random(3) as usize] + page * 8, (0x4_0000 + (random(16) << 12)) | bits(&mut random)),
            3 => {
                r.word(root, (root + 0x1000) | bits(&mut random) & !(1 << 51));
                r.word(root + 0x1000, directory | bits(&mut random));
                let large = if random(6) == 0 { PAGE_SIZE } else { 0 };
                r.word(directory + which * 8, if large == 0 { leaves[random(3) as usize] } else { 0 } | large | bits(&mut random));
                b.flush(&s, tlb::invlpg(va, 0));
            }
            _ => {
                let access = Access {
                    kind: [Operation::Read, Operation::Write, Operation::Fetch][random(3) as usize],
                    by: [By::Supervisor, By::User][random(2) as usize],
                };
                let paging = b.paging(&s);
                let answer = b.shortcuts.find(memory, &paging, va, access);
                let before = all();
                let outcome = walk(&mut &*memory, &paging, va, access);
                let after = all();
                match (answer, outcome) {
                    (Some(page), _) => {
                        assert_eq!((outcome, before == after), (Outcome::Mapped(page), true), "step {step}: {access:?} to {va:#x}");
                        found += 1;
                    }
                    // Some bit was missing in the tables, and is there now.
                    (None, Outcome::Mapped(page)) if page.size == Size::Small => {
                        assert_eq!(b.shortcuts.find(memory, &paging, va, access), Some(page), "step {step}");
                        left += 1;
                    }
                    _ => {}
                }
            }
        }
    }
    assert!(found > 10_000 && left > 1_000, "{found} {left}");
}

#[test]
fn faults_say_what_was_wrong_and_leave_memory_alone() {
    let r = Rig::new(1);
    let (mut b, s) = (r.bus(0), kernel());
    r.word(TABLE + 0x81 * 8, 0);
    r.word(TABLE + 0x82 * 8, 0x8_2000 | PRESENT);
    r.word(TABLE + 0x83 * 8, 1 << 51 | ALL);
    // 2 MiB to 4 MiB: a table where no memory is.
    r.word(0x3008, 0x10_0000_0000 | ALL);
    let fault = |code, at| Err(Exception::page_fault(code, at));
    assert_eq!(read(&mut b, &s, 0x8_1ff8), fault(0, 0x8_1ff8));
    assert_eq!(read(&mut b, &s, 0x8_0ffc), fault(0, 0x8_1000), "the second page is the one that is missing");
    r.word(0x8_0ff8, 5);
    assert_eq!(b.write(&s, 0x8_0ffc, By::Supervisor, &[1; 8]), Err(Exception::page_fault(2, 0x8_1000)));
    assert_eq!(r.peek(0x8_0ff8), 5, "no half of a write");
    assert_eq!(b.write(&s, 0x8_2000, By::Supervisor, &[1]), Err(Exception::page_fault(3, 0x8_2000)));
    let mut byte = [0];
    assert_eq!(b.read(&s, 0x8_2000, By::User, &mut byte), Err(Exception::page_fault(5, 0x8_2000)));
    assert_eq!(read(&mut b, &s, 0x8_3000), fault(9, 0x8_3000), "a reserved bit");
    assert_eq!(read(&mut b, &s, 0x20_0000), fault(9, 0x20_0000), "the table isn't memory");
    assert_eq!(read(&mut b, &s, 0x8000_0000_0000), Err(Exception::protection(0)));
    // The tables allow by now what the cached entry refused: no fault.
    r.word(TABLE + 0x82 * 8, 0x8_2000 | ALL);
    assert_eq!(b.write(&s, 0x8_2000, By::Supervisor, &[9]), Ok(()));
    assert_eq!(b.read(&s, 0x8_2000, By::User, &mut byte), Ok(()));
}

#[test]
fn without_paging_an_address_is_the_physical_one() {
    let r = Rig::new(1);
    let (mut b, mut s) = (r.bus(0), CpuState::reset(true));
    r.word(0x9_0000, 0x77);
    assert_eq!(read(&mut b, &s, 0x9_0000), Ok(0x77));
    assert_eq!(b.counters.walks, 0);
    s.cr0 |= cr0::PG | cr0::PE;
    assert_eq!(b.unsupported, None);
    b.flush(&s, tlb::mov_cr0(cr0::PE, s.cr0));
    assert!(b.unsupported.is_some(), "32-bit paging");
}

#[test]
fn a_fetch_ends_with_its_page() {
    let r = Rig::new(1);
    let (mut b, s) = (r.bus(0), kernel());
    r.word(0x8_0ff8, 0x0807_0605_0403_0201);
    r.word(TABLE + 0x84 * 8, 0x8_4000 | ALL | emu_x86walk::NO_EXECUTE);
    let mut bytes = [0; 15];
    assert_eq!(b.fetch(&s, 0x8_0ffd, &mut bytes), Ok(3));
    assert_eq!(bytes[..3], [6, 7, 8]);
    assert_eq!(b.fetch(&s, 0x8_0000, &mut bytes), Ok(15));
    assert_eq!(b.fetch(&s, 0x8_4000, &mut bytes), Err(Exception::page_fault(0x11, 0x8_4000)));
    assert_eq!(b.fetch(&s, 0xc000_0000, &mut bytes), Ok(15));
    assert_eq!((bytes, r.devices.seen()), ([0xff; 15], vec![]), "no device runs code");
}

#[test]
fn a_locked_update_is_one_step_among_vcpus() {
    let r = Rig::new(2);
    let s = kernel();
    // An aligned one, and on x86-64 one that no other architecture could do.
    let places: &[(u64, usize)] =
        if cfg!(target_arch = "x86_64") { &[(0x9_0000, 8), (0x9_0103, 4), (0x9_0200, 16)] } else { &[(0x9_0000, 8)] };
    std::thread::scope(|scope| {
        for cpu in 0..2 {
            let (r, s) = (&r, &s);
            scope.spawn(move || {
                let mut b = r.bus(cpu);
                for _ in 0..20_000 {
                    for &(at, size) in places {
                        b.update(s, at, By::Supervisor, size, true, &mut |old| Some(old + 1)).expect("writable");
                    }
                }
            });
        }
    });
    let mut b = r.bus(0);
    for &(at, size) in places {
        b.update(&s, at, By::Supervisor, size, true, &mut |old| {
            assert_eq!(old & (u128::MAX >> (128 - 8 * size)), 40_000, "{at:#x}");
            None
        })
        .expect("writable");
    }
}

/// Over the end of a cache line and of a page, while the other vCPU does the same, and plain locked ones to a part of the bytes.
#[test]
fn a_locked_update_over_a_line_or_a_page_is_one_step_among_vcpus() {
    const ROUNDS: u64 = 3000;
    const LINE: u64 = 0x9_003c;
    const PAGES: u64 = 0x9_0ffc;
    const SWAPPED: u64 = 0x9_00bc;
    let r = Rig::new(2);
    let s = kernel();
    // The next page is somewhere else.
    r.word(TABLE + 0x91 * 8, 0x9_5000 | ALL);
    let ready = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        for cpu in 0..2 {
            let (r, s, ready) = (&r, &s, &ready);
            scope.spawn(move || {
                let (mut b, bell) = (r.bus(cpu), &r.inner.mail[cpu].bell);
                let mine = u64::from_ne_bytes([cpu as u8 + 1; 8]);
                b.enter();
                ready.wait();
                for n in 0..ROUNDS {
                    let mut add =
                        |at, size, what: u128| b.update(s, at, By::Supervisor, size, true, &mut |old| Some(old + what)).expect("writable");
                    add(LINE, 8, 1 << 32 | 1);
                    add(LINE + 4, 4, 1);
                    add(PAGES, 8, 1 << 32 | 1);
                    add(PAGES - 4, 8, 1 << 32);
                    let mut old = 0;
                    b.update(s, SWAPPED, By::Supervisor, 8, true, &mut |was| {
                        old = was as u64;
                        Some(mine.into())
                    })
                    .expect("writable");
                    assert!([0, 0x0101_0101_0101_0101, 0x0202_0202_0202_0202].contains(&old), "{old:x} was never stored");
                    assert_eq!(b.counters.split_locks, 3 * (n + 1), "only those that cross");
                    // As the vCPU's loop does it.
                    while bell.is_rung() {
                        bell.take();
                        b.outside(|_| ());
                    }
                }
            });
        }
    });
    let all = 2 * ROUNDS;
    assert_eq!(r.peek(LINE & !7) >> 32, all, "at the end of the line");
    assert_eq!(r.peek(LINE + 4) as u32, 2 * all as u32, "at the start of the next");
    assert_eq!((r.peek(PAGES & !7) >> 32, r.peek(0x9_5000)), (2 * all, all), "in two pages");
}

#[test]
fn an_update_over_two_pages_and_one_that_stores_nothing() {
    let r = Rig::new(1);
    let (mut b, s) = (r.bus(0), kernel());
    r.word(0x9_0ff8, 0x1122_3344_5566_7788);
    r.word(0x9_1000, 0x99aa_bbcc_ddee_ff00);
    for locked in [false, true] {
        let mut seen = 0;
        b.update(&s, 0x9_0ffc, By::Supervisor, 8, locked, &mut |old| {
            seen = old;
            None
        })
        .expect("writable");
        assert_eq!(seen, 0xddee_ff00_1122_3344);
    }
    b.update(&s, 0x9_0ffc, By::Supervisor, 8, true, &mut |old| Some(!old)).expect("writable");
    assert_eq!((r.peek(0x9_0ff8), r.peek(0x9_1000)), (0xeedd_ccbb_5566_7788, 0x99aa_bbcc_2211_00ff));
    // A read-only page refuses it before the function runs.
    r.word(TABLE + 0x92 * 8, 0x9_2000 | PRESENT);
    let refused = b.update(&s, 0x9_2000, By::Supervisor, 4, true, &mut |_| unreachable!());
    assert_eq!(refused, Err(Exception::page_fault(3, 0x9_2000)));
}

#[test]
fn what_is_not_memory_is_the_boards_or_the_apics() {
    let r = Rig::new(1);
    let (mut b, s) = (r.bus(0), kernel());
    let mut word = [0; 4];
    b.read(&s, 0xd000_1004, By::Supervisor, &mut word).expect("mapped");
    assert_eq!(u32::from_le_bytes(word), 0xd000_1004);
    b.write(&s, 0xd000_1008, By::Supervisor, &[1, 2]).expect("mapped");
    b.update(&s, 0xd000_1010, By::Supervisor, 4, true, &mut |old| Some(old + 1)).expect("mapped");
    let at = |what, at: u64, bytes: &[u8]| (what, at, bytes.to_vec());
    let seen = [
        at('r', 0xd000_1004, &[0; 4]),
        at('w', 0xd000_1008, &[1, 2]),
        at('r', 0xd000_1010, &[0; 4]),
        at('w', 0xd000_1010, &[0x11, 0x10, 0, 0xd0]),
    ];
    assert_eq!(r.devices.seen(), seen);
    assert!(b.plain(&s, 0x9_0000, true) && !b.plain(&s, 0xd000_0000, false) && !b.plain(&s, 0x1_0000_0000, false));

    // The APIC, at the address the guest gave it.
    let version = |b: &mut Bus<'_>, page: u64| {
        let mut word = [0; 4];
        b.read(&s, page + 0x30, By::Supervisor, &mut word).expect("mapped");
        u32::from_le_bytes(word)
    };
    assert_eq!(version(&mut b, BASE_ADDRESS), emu_lapic::VERSION);
    b.msr_write(IA32_APIC_BASE, 0xd000_2000 | BASE_ENABLE | BASE_BSP).expect("a page");
    assert_eq!((version(&mut b, 0xd000_2000), version(&mut b, BASE_ADDRESS)), (emu_lapic::VERSION, 0xfee0_0030));
    b.write(&s, 0xd000_20f0, By::Supervisor, &0x1ffu32.to_le_bytes()).expect("mapped");
    r.devices.seen();

    // A level-triggered interrupt from the board to its end.
    irq::send_message(&r.inner.mail, Message { vector: 0x51, dest: 0, logical: false, delivery: 0, level: true });
    b.irq.collect(&r.inner.mail[0]);
    let mut open = s.clone();
    open.rflags |= emu_x86cpu::rflags::IF;
    assert_eq!(b.irq.take(&open), Some(emu_x86cpu::Event::Interrupt(0x51)));
    b.write(&s, 0xd000_20b0, By::Supervisor, &[0; 4]).expect("mapped");
    assert_eq!(r.devices.seen(), [at('e', 0x51, &[])]);
}

/// A device is asked once for each byte, and in 1, 2, 4 or 8 bytes: an emulated board has no others.
#[test]
fn a_board_gets_the_sizes_it_knows() {
    let r = Rig::new(1);
    let (mut b, s) = (r.bus(0), kernel());
    let sizes = || r.devices.seen().into_iter().map(|(what, at, bytes)| (what, at & 0xffff, bytes.len())).collect::<Vec<_>>();
    let mut bytes = [0; 16];
    b.read(&s, 0xd000_1008, By::Supervisor, &mut bytes).expect("mapped");
    assert_eq!(sizes(), [('r', 0x1008, 8), ('r', 0x1010, 8)]);
    assert_eq!((bytes[..2].to_vec(), bytes[8..10].to_vec()), (vec![8, 0x10], vec![0x10, 0x10]));
    b.write(&s, 0xd000_1ffd, By::Supervisor, &[1, 2, 3, 4, 5, 6, 7, 8]).expect("mapped");
    assert_eq!(
        r.devices.seen(),
        [('w', 0xd000_1ffd, vec![1]), ('w', 0xd000_1ffe, vec![2, 3]), ('w', 0xd000_2000, vec![4, 5, 6, 7]), ('w', 0xd000_2004, vec![8])]
    );
    // One that a device's register is at an odd place for is still one.
    b.read(&s, 0xd000_1002, By::Supervisor, &mut bytes[..4]).expect("mapped");
    assert_eq!(sizes(), [('r', 0x1002, 4)]);
    // Locked: over a line, over a page, and in neither.
    b.update(&s, 0xd000_103c, By::Supervisor, 8, true, &mut |old| Some(old)).expect("mapped");
    assert_eq!(sizes(), [('r', 0x103c, 8), ('w', 0x103c, 8)]);
    b.update(&s, 0xd000_1ffe, By::Supervisor, 4, true, &mut |old| Some(old)).expect("mapped");
    assert_eq!(sizes(), [('r', 0x1ffe, 2), ('r', 0x2000, 2), ('w', 0x1ffe, 2), ('w', 0x2000, 2)]);
    b.update(&s, 0xd000_1040, By::Supervisor, 16, true, &mut |old| Some(old)).expect("mapped");
    assert_eq!(sizes(), [('r', 0x1040, 8), ('r', 0x1048, 8), ('w', 0x1040, 8), ('w', 0x1048, 8)]);
}

#[test]
fn the_apics_page_hides_ram() {
    let r = Rig::new(1);
    let (mut b, s) = (r.bus(0), kernel());
    r.word(0x9_0030, 0x1111);
    r.word(0x9_0080, 0x2222);
    assert!(b.plain(&s, 0x9_0000, true));
    assert!(b.code_page(&s, 0x9_0000).is_some());
    b.msr_write(IA32_APIC_BASE, 0x9_0000 | BASE_ENABLE | BASE_BSP).expect("a page");
    let mut word = [0; 4];
    b.read(&s, 0x9_0030, By::Supervisor, &mut word).expect("mapped");
    assert_eq!(u32::from_le_bytes(word), emu_lapic::VERSION);
    b.write(&s, 0x9_0080, By::Supervisor, &[0x30, 0, 0, 0]).expect("mapped");
    b.update(&s, 0x9_0080, By::Supervisor, 4, true, &mut |old| Some(old + 1)).expect("mapped");
    assert_eq!((b.irq.lapic.tpr, r.peek(0x9_0080)), (0x31, 0x2222));
    let mut bytes = [0; 15];
    assert_eq!((b.fetch(&s, 0x9_0030, &mut bytes), bytes), (Ok(15), [0xff; 15]));
    assert!(!b.plain(&s, 0x9_0000, false) && b.code_page(&s, 0x9_0000).is_none());
    assert_eq!(r.devices.seen(), []);
    b.msr_write(IA32_APIC_BASE, BASE_ADDRESS | BASE_ENABLE | BASE_BSP).expect("a page");
    assert_eq!(read(&mut b, &s, 0x9_0030), Ok(0x1111));
}

#[test]
fn the_apics_msrs_and_its_timer() {
    let r = Rig::new(2);
    let (mut b, mut s) = (r.bus(0), kernel());
    s.rflags |= emu_x86cpu::rflags::IF;
    assert_eq!(b.msr_read(0x802), Err(REFUSED), "not in x2APIC mode");
    b.msr_write(IA32_APIC_BASE, BASE_ADDRESS | BASE_ENABLE | BASE_X2APIC | BASE_BSP).expect("x2APIC mode");
    assert_eq!(b.msr_write(IA32_APIC_BASE, BASE_ADDRESS | BASE_ENABLE | BASE_BSP), Err(REFUSED), "not back in one step");
    b.msr_write(0x80f, 0x1ff).expect("on");
    // An IPI to the other vCPU, whose APIC takes none until it is on, and one to itself.
    b.msr_write(0x830, 1 << 32 | 0x4040).expect("sent");
    assert_eq!([0, 1].map(|i| r.inner.mail[i].bell.take()), [0, 0]);
    r.bus(1).apic_write(APIC_SVR, &0x1ff_u32.to_le_bytes());
    b.msr_write(0x830, 1 << 32 | 0x4040).expect("sent");
    assert_eq!([0, 1].map(|i| r.inner.mail[i].bell.take()), [0, request::MAIL]);
    b.msr_write(0x83f, 0x41).expect("sent");
    b.irq.collect(&r.inner.mail[0]);
    assert_eq!(b.irq.take(&s), Some(emu_x86cpu::Event::Interrupt(0x41)));
    b.msr_write(0x80b, 0).expect("ended");

    // TSC-deadline mode, with a guest TSC that isn't the machine's.
    s.msr.tsc_offset = 50_000;
    b.offset = 50_000;
    b.msr_write(0x832, 2 << 17 | 0x42).expect("the timer's entry");
    b.msr_write(IA32_TSC_DEADLINE, 51_500).expect("armed");
    assert_eq!(b.msr_read(IA32_TSC_DEADLINE), Ok(51_500));
    assert_eq!(r.inner.source.when(b.irq.lapic.next_timer(), r.inner.source.now(), b.offset), 1500);
    assert_eq!(b.irq.take(&s), None);
    r.clock.0.store(1500, Ordering::SeqCst);
    assert_eq!(b.msr_read(IA32_TSC_DEADLINE), Ok(0));
    assert_eq!(b.irq.take(&s), Some(emu_x86cpu::Event::Interrupt(0x42)));
    assert_eq!(b.cpuid(1, 0)[3] >> 9 & 1, 1);
    b.msr_write(IA32_APIC_BASE, BASE_ADDRESS | BASE_BSP).expect("off");
    assert_eq!(b.cpuid(1, 0)[3] >> 9 & 1, 0);
}

#[test]
fn a_block_that_did_something_else_is_noticed() {
    use crate::check::{Short, Trace, Verdict};
    use emu_x86run::Left;

    // add rax, rbx; mov [0x9000], rax; or ecx, [0x9000]; mov edx, [0xd0000000]; jmp to itself
    let code: [&[u8]; 5] = [
        &[0x48, 0x01, 0xd8],
        &[0x48, 0x89, 0x04, 0x25, 0, 0x90, 0, 0],
        &[0x0b, 0x0c, 0x25, 0, 0x90, 0, 0],
        &[0x67, 0x8b, 0x14, 0x25, 0, 0, 0, 0xd0],
        &[0xeb, 0xfe],
    ];
    let (r, mut s) = (Rig::new(1), kernel());
    let mut b = r.bus(0);
    assert!(b.memory.write(0x8000, &code.concat()));
    (s.rip, s.gpr[0], s.gpr[3], s.gpr[1]) = (0x8000, 0xff, 0x1_0000_0001, 0x30);
    let trace = Trace::new(&s, &mut b);
    assert_eq!((r.peek(0x9000), r.devices.seen()), (0, vec![]), "nobody saw that");
    let compare = |s: &CpuState| trace.compare(s, &r.inner.memory, &Left::Interpret);

    assert_eq!(compare(&s), Verdict::Same, "it may stop before the first");
    for at in [0x8003u64, 0x800b, 0x8012] {
        emu_x86interp::turn(&mut s, &mut b, &emu_x86dec::Model::ANDROID).expect("no shutdown");
        assert_eq!((s.rip, compare(&s)), (at, Verdict::Same));
    }
    assert_eq!((s.gpr[1], r.peek(0x9000)), (0x130, 0x1_0000_0100));
    // OR leaves AF open (SDM 2B), and nothing else.
    s.rflags ^= rflags::AF;
    assert_eq!(compare(&s), Verdict::Same);
    let changes: [fn(&mut CpuState); 5] =
        [|s| s.gpr[9] ^= 1, |s| s.rflags ^= rflags::ZF, |s| s.fpu.0[175] ^= 1, |s| s.rip = 0x800b, |s| s.rflags ^= rflags::IF];
    for (n, change) in changes.iter().enumerate() {
        let mut other = s.clone();
        change(&mut other);
        assert!(matches!(compare(&other), Verdict::Wrong(_)), "change {n}");
    }
    r.word(0x9000, 0x1_0000_0101);
    assert!(matches!(compare(&s), Verdict::Wrong(w) if w.starts_with("memory at 9000")));
    // Past the device it doesn't know.
    s.rip = 0x801a;
    assert_eq!(compare(&s), Verdict::Partly(Short::Reach));
}

/// Host memory that is mapped for the guest, as a renderer's buffer is.
const SHARED: u64 = 0xd000_0000;

/// What `code` at 0x8000 is taken for when it ends as `end` says, `ends` with a word in RAM at 0x9000 and one at [`SHARED`]. Both are 0
/// before, and RAX is 5, RBX [`SHARED`], RSI 0x9000 and RSP 0xa000.
fn beside_others(code: &[&[u8]], ends: [u32; 2], end: impl Fn(&mut CpuState)) -> crate::check::Verdict {
    let (r, mut s) = (Rig::new(1), kernel());
    let other = Arc::new(GuestRam::new(0, 1 << 16).expect("RAM"));
    r.inner.memory.map(Arc::new(emu_hvf::RamRange::new(other, 0, 1 << 16).expect("in it")), SHARED).expect("free");
    let mut b = r.bus(0);
    assert!(b.memory.write(0x8000, &code.concat()));
    (s.rip, s.gpr[0], s.gpr[3], s.gpr[6], s.gpr[4]) = (0x8000, 5, SHARED, 0x9000, 0xa000);
    s.cr4 |= cr4::OSFXSR;
    let trace = crate::check::Trace::new(&s, &mut b);
    for (at, value) in [0x9000, SHARED].into_iter().zip(ends) {
        assert!(b.memory.write(at, &value.to_le_bytes()));
    }
    end(&mut s);
    trace.compare(&s, &r.inner.memory, &emu_x86run::Left::NoBlock { from: None })
}

/// The renderer stores between the two, and generated code finds another value than the interpreter did. Only that, and what comes of it,
/// may differ.
#[test]
fn what_others_do_to_mapped_memory_is_no_mistake_of_a_block() {
    use crate::check::{Short, Verdict};
    const THEIRS: Verdict = Verdict::Partly(Short::Shared);
    let wrong = |v: Verdict| matches!(v, Verdict::Wrong(_));

    // mov [rsi], eax; inc edi; mov ecx, [rbx]; lea edx, [rcx + 1]; inc r8d; mov ecx, r8d; jmp to the first
    let code: [&[u8]; 7] =
        [&[0x89, 0x06], &[0xff, 0xc7], &[0x8b, 0x0b], &[0x8d, 0x51, 1], &[0x41, 0xff, 0xc0], &[0x44, 0x89, 0xc1], &[0xeb, 0xef]];
    let end = |loaded: u64| {
        move |s: &mut CpuState| {
            (s.gpr[7], s.gpr[2], s.gpr[8], s.gpr[1]) = (1, loaded + 1, 1, 1);
            s.rflags &= !rflags::ARITHMETIC;
        }
    };
    assert_eq!(beside_others(&code, [5, 0], end(0)), Verdict::Same, "nobody stored there");
    assert_eq!(beside_others(&code, [5, 7], end(7)), THEIRS);
    // Before the access: a register, and a store.
    assert!(wrong(beside_others(&code, [5, 7], |s| (end(7)(s), s.gpr[7] = 2).0)));
    assert!(wrong(beside_others(&code, [6, 7], end(7))));
    // After it, what doesn't come from there: ECX, too, is another value by then.
    assert!(wrong(beside_others(&code, [5, 7], |s| (end(7)(s), s.gpr[8] = 2).0)));
    assert!(wrong(beside_others(&code, [5, 7], |s| (end(7)(s), s.gpr[1] = 7).0)));
    assert!(wrong(beside_others(&code, [5, 7], |s| (end(7)(s), s.rflags ^= rflags::ZF).0)));
    assert!(wrong(beside_others(&code, [5, 7], |s| (end(7)(s), s.fpu.0[175] ^= 1).0)));
    // Stopped before the access, as at a TLB miss, and wrong there. And it never goes elsewhere.
    let at_the_load = |s: &mut CpuState| (s.rip, s.gpr[7]) = (0x8004, 1);
    assert_eq!(beside_others(&code, [5, 7], at_the_load), Verdict::Same);
    assert!(wrong(beside_others(&code, [5, 7], |s| (at_the_load(s), s.gpr[2] = 8).0)));
    assert!(wrong(beside_others(&code, [5, 7], |s| (end(7)(s), s.rip = 0x8100).0)));

    // The same without such memory: mov ecx, [rsi + 4] for the load.
    let mut plain = code;
    plain[2] = &[0x8b, 0x4e, 4];
    let end_plain = |loaded: u64| move |s: &mut CpuState| (end(loaded)(s), s.rip = 0x8000).0;
    plain[6] = &[0xeb, 0xee];
    assert_eq!(beside_others(&plain, [5, 7], end_plain(0)), Verdict::Same);
    assert!(wrong(beside_others(&plain, [5, 7], end_plain(7))));
}

/// Its value may decide on a jump, and go through RAM and back. A store there is seen by nobody but them.
#[test]
fn what_comes_of_mapped_memory_is_followed() {
    use crate::check::{Short, Verdict};
    const THEIRS: Verdict = Verdict::Partly(Short::Shared);
    let wrong = |v: Verdict| matches!(v, Verdict::Wrong(_));

    // inc edi; cmp [rbx], eax; je 0x8010, which the interpreter doesn't
    let jump: [&[u8]; 3] = [&[0xff, 0xc7], &[0x39, 0x03], &[0x74, 0x0a]];
    let equal = |s: &mut CpuState| {
        (s.rip, s.gpr[7]) = (0x8010, 1);
        s.rflags = s.rflags & !rflags::ARITHMETIC | rflags::ZF | rflags::PF;
    };
    assert_eq!(beside_others(&jump, [0, 5], equal), THEIRS);
    assert!(wrong(beside_others(&jump, [0, 5], |s| (equal(s), s.gpr[7] = 2).0)), "what it did before the jump is known");
    // add edi, 1 between them: the flags are its own then.
    let own: [&[u8]; 3] = [&[0x39, 0x03], &[0x83, 0xc7, 1], &[0x74, 0x09]];
    assert!(wrong(beside_others(&own, [0, 5], equal)), "a jump that has nothing to do with that memory");

    // mov ecx, [rbx]; push rcx; pop rdx; mov [rsi], edx; jmp to itself
    let through: [&[u8]; 5] = [&[0x8b, 0x0b], &[0x51], &[0x5a], &[0x89, 0x16], &[0xeb, 0xfe]];
    let end = |s: &mut CpuState| (s.rip, s.gpr[1], s.gpr[2]) = (0x8006, 7, 7);
    let pushed = beside_others(&through, [7, 7], end);
    assert_eq!(pushed, THEIRS);
    assert!(wrong(beside_others(&through, [7, 7], |s| (end(s), s.gpr[5] = 1).0)));

    // mov [rbx], eax; mov ecx, [rbx]; jmp to itself: somebody else's 6 came after its 5
    let store: [&[u8]; 3] = [&[0x89, 0x03], &[0x8b, 0x0b], &[0xeb, 0xfe]];
    let end = |loaded: u64| move |s: &mut CpuState| (s.rip, s.gpr[1]) = (0x8004, loaded);
    assert_eq!(beside_others(&store, [0, 5], end(5)), Verdict::Same);
    assert_eq!(beside_others(&store, [0, 6], end(6)), THEIRS);
    assert_eq!(beside_others(&store, [0, 6], end(5)), THEIRS);

    // ldmxcsr [rbx]; jmp to itself. The table of what an instruction writes doesn't have MXCSR for it: then nothing is excused.
    let unknown: [&[u8]; 2] = [&[0x0f, 0xae, 0x13], &[0xeb, 0xfe]];
    let end = |loaded: u8| move |s: &mut CpuState| (s.rip, s.fpu.0[24], s.fpu.0[25]) = (0x8003, loaded, 0);
    assert_eq!(beside_others(&unknown, [0, 0], end(0)), Verdict::Same);
    assert!(wrong(beside_others(&unknown, [0, 1], end(1))));
}

/// The trace ends at the clock, and generated code reads it and comes back: a kernel measures its clock in such a loop.
#[test]
fn a_loop_around_the_clock_is_checked_in_part() {
    use crate::check::{Short, Trace, Verdict};
    use emu_x86run::Left;

    // rdtsc, or a load from a device, which the interpreter makes; dec esi; jmp to the first
    let clock: &[u8] = &[0x0f, 0x31];
    let device: &[u8] = &[0x67, 0x8b, 0x14, 0x25, 0, 0, 0, 0xd0];
    for (first, goes_on) in [(clock, true), (device, false)] {
        let (r, mut s) = (Rig::new(1), kernel());
        let mut b = r.bus(0);
        let back = 0u8.wrapping_sub(first.len() as u8 + 4);
        assert!(b.memory.write(0x8000, &[first, &[0xff, 0xce, 0xeb, back]].concat()));
        (s.rip, s.gpr[6]) = (0x8000, 9);
        let trace = Trace::new(&s, &mut b);
        let compare = |s: &CpuState, left| trace.compare(s, &r.inner.memory, &left);
        assert_eq!(compare(&s, Left::Interpret), Verdict::Same);
        (s.gpr[0], s.gpr[6]) = (0x1234, 8);
        let jumped = compare(&s, Left::NoBlock { from: None });
        assert!(if goes_on { jumped == Verdict::Partly(Short::Reach) } else { matches!(jumped, Verdict::Wrong(_)) }, "{jumped:?}");
        assert!(matches!(compare(&s, Left::Interpret), Verdict::Wrong(_)), "it stopped there, and didn't come back");
        // Nothing in the loop writes these.
        let changes: [fn(&mut CpuState); 3] = [|s| s.gpr[9] ^= 1, |s| s.fpu.0[175] ^= 1, |s| s.rflags ^= rflags::IF];
        for (n, change) in changes.iter().enumerate() {
            let mut other = s.clone();
            change(&mut other);
            assert!(matches!(compare(&other, Left::NoBlock { from: None }), Verdict::Wrong(_)), "change {n}");
        }
    }
}

/// The interpreter follows a `rep stos` for a few pages only, and generated code is done with it: that counts as checked in part.
#[test]
fn a_long_rep_is_checked_in_part_and_says_so() {
    use crate::check::{Short, Trace, Verdict};
    use emu_x86run::Left;

    // rep stosb; jmp to itself
    let (r, mut s) = (Rig::new(1), kernel());
    let mut b = r.bus(0);
    assert!(b.memory.write(0x8000, &[0xf3, 0xaa, 0xeb, 0xfe]));
    (s.rip, s.gpr[7], s.gpr[1]) = (0x8000, 0x1_0000, 0x1_0000);
    let trace = Trace::new(&s, &mut b);
    let compare = |s: &CpuState| trace.compare(s, &r.inner.memory, &Left::Interpret);
    let mut done = s.clone();
    (done.rip, done.gpr[7], done.gpr[1]) = (0x8002, 0x2_0000, 0);
    assert_eq!(compare(&done), Verdict::Partly(Short::Rep));
    // Still in it, further than the trace.
    (done.rip, done.gpr[7], done.gpr[1]) = (0x8000, 0x1_f000, 0x1000);
    assert_eq!(compare(&done), Verdict::Partly(Short::Rep));
    // Not a byte of it: as it began.
    assert_eq!(compare(&s), Verdict::Same);
    done.gpr[1] = s.gpr[1] + 1;
    assert!(matches!(compare(&done), Verdict::Wrong(_)), "the count only goes down");
}

/// `rep movsb` asks for several bytes at once. A dirty bit without a store tells the guest of one that never was.
#[test]
fn a_move_whose_load_faults_leaves_the_destination_clean() {
    let r = Rig::new(1);
    let (from, to) = (0x2_0000, 0x3_0000);
    let entry = |at: u64| TABLE + (at >> 12) * 8;
    let mut bus = r.bus(0);
    bus.enter();
    let insn = emu_x86dec::decode(r.inner.decodes, emu_x86dec::Mode::Bits64, &[0xf3, 0xa4], 0x8000).expect("rep movsb");
    let start = |s: &mut CpuState| (s.gpr[1], s.gpr[6], s.gpr[7]) = (64, from, to);
    for there in [false, true] {
        r.word(entry(from), from | if there { ALL } else { 0 });
        let mut s = kernel();
        start(&mut s);
        bus.flush(&s, Flush::All);
        assert_eq!(emu_x86interp::step(&mut s, &mut bus, &insn).is_ok(), there);
        assert_eq!((s.gpr[1] == 0, r.peek(entry(to)) & DIRTY != 0), (there, there));
    }
}

/// See [`Irq::refused`]: by each way that the guest turns its APIC off.
#[test]
fn a_level_interrupt_in_the_mail_outlives_the_apic() {
    let message = Message { vector: 0x61, dest: 0, logical: false, delivery: 0, level: true };
    let on = |b: &mut Bus<'_>| b.apic_write(APIC_SVR, &0x1ff_u32.to_le_bytes());
    for by_msr in [false, true] {
        let r = Rig::new(1);
        let mut b = r.bus(0);
        if by_msr {
            b.msr_write(IA32_APIC_BASE, BASE_ADDRESS | BASE_ENABLE | BASE_BSP | BASE_X2APIC).expect("x2APIC mode");
            b.msr_write(X2APIC_SVR, 0x1ff).expect("the APIC on");
        } else {
            on(&mut b);
        }
        assert!(irq::send_message(&r.inner.mail, message));
        if by_msr {
            b.msr_write(X2APIC_SVR, 0xff).expect("and off");
        } else {
            b.apic_write(APIC_SVR, &0xff_u32.to_le_bytes());
        }
        b.irq.collect(&r.inner.mail[0]);
        b.end_refused();
        assert_eq!(b.irq.lapic.pending(), None);
        assert!(!r.devices.seen().iter().any(|(what, ..)| *what == 'e'), "it is requested, and ends later");
        if by_msr {
            b.msr_write(X2APIC_SVR, 0x1ff).expect("and on");
        } else {
            on(&mut b);
        }
        assert_eq!(b.irq.lapic.pending(), Some(0x61));
    }
    // It was sent when the APIC was on, and is found when it is off.
    let r = Rig::new(1);
    let mut b = r.bus(0);
    on(&mut b);
    r.inner.mail[0].post(emu_lapic::Delivery::Fixed, 0x61, true);
    b.irq.change().svr = 0xff;
    b.irq.collect(&r.inner.mail[0]);
    b.end_refused();
    assert_eq!(r.devices.seen(), [('e', 0x61, vec![])]);
}

/// A guest may map another page in its handler of a page fault without an `invlpg`: the fault did that (SDM 5.10.4.1). Here a small page
/// takes the place of a large one. The large one mustn't be there any more when the small one has left the TLB.
#[test]
fn a_fault_drops_a_large_page_that_a_small_one_replaces() {
    const VA: u64 = 0x29_0000;
    const WRITE: Access = Access { kind: Operation::Write, by: By::Supervisor };
    let r = Rig::new(1);
    r.word(0x9_0000, 0x01d);
    r.word(0xa_0000, 0x4e3);
    r.word(0x3000 + 8, PRESENT | USER | PAGE_SIZE);
    // Addresses 4 MiB on share the small table's slots.
    r.word(0x3000 + 3 * 8, TABLE | ALL);
    let (mut b, mut s) = (r.bus(0), kernel());
    assert_eq!(read(&mut b, &s, VA), Ok(0x01d));
    let fault = b.translate(&s, VA, WRITE).expect_err("it is read-only");
    // There are no handlers here, so that ends the vCPU.
    assert!(deliver(&mut s, &mut b, Event::Exception(fault)).is_err());
    assert_eq!(s.cr2, VA);
    r.word(0x6000 + 0x90 * 8, 0xa_0000 | ALL);
    r.word(0x3000 + 8, 0x6000 | ALL);
    assert_eq!(b.translate(&s, VA, WRITE), Ok(0xa_0000));
    read(&mut b, &s, VA + (4 << 20)).expect("mapped");
    assert_eq!(read(&mut b, &s, VA), Ok(0x4e3));
}
