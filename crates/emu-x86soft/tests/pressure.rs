//! Too little memory, on 1 to 4 vCPUs: pages of code are dropped and read again by a disk while other vCPUs run them, and their frames
//! become other code, data and page tables at once.
//!
//! The guest is a small kernel that maps pages of files when somebody touches them. A few processes, each with PCIDs, share the first half
//! of their addresses and have files of their own in the rest; the frames are enough for a part of that. A fault takes a lock, then:
//!
//! - victims lose their entries in every process that maps them, an interrupt makes everyone drop what they may have, by INVLPG, by
//!   INVPCID or a load of CR3, or when that process comes next, and all answer;
//! - some victims are page tables, with all that they mapped;
//! - their frames are filled anew: by two disks, whose threads write whenever they like, a piece at a time, by a vCPU that copies, or
//!   with zeros for a page table;
//! - and only then the entries for the new pages are made, a few more of them than was asked for.
//!
//! **What a page holds never changes**, and that is why every answer is known, whatever falls between what: a file's page has a number,
//! functions that return it or go on into other pages by direct and indirect jumps, and an instruction with half of itself in the next
//! page. User mode calls these at random, reads the number, and writes it, or the same bytes of an instruction, where they are already.
//! So a number that isn't the page's comes from an old block, an old translation, or a store that went to a frame's next owner. In the end
//! all frames and page tables are compared with what they have to hold.
//!
//! What the kernel does is decided here ([`Pager`]), at a port, and done by the guest ([`act`]).
//!
//! `SIMEE_X86_PRESSURE_SEEDS` is how many seeds to run, `SIMEE_X86_PRESSURE_SEED` the first.

mod rig;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use emu_hvf::GuestRam;
use emu_x86cpu::cr4;
use iced_x86::code_asm::*;
use rig::*;
use simee_emu_x86soft::{End, Engine};

type Asm = Result<(), IcedError>;

const SEEDS: u64 = 4;
/// In a [`full`] run.
const MANY_SEEDS: u64 = 60;
/// What each vCPU does in one.
const CALLS: u32 = 2_000;
const MANY_CALLS: u32 = 20_000;

const PAGE: u64 = 4096;
const RAM_SIZE: u64 = 32 << 20;
/// 2 MiB of addresses each, of which the first pages are used.
const REGIONS: usize = 4;
const REGION_PAGES: usize = 16;
const PAGES: usize = REGIONS * REGION_PAGES;
/// These are the same in every process.
const SHARED_PAGES: usize = PAGES / 2;
const SPACES: usize = 8;
const FILES: usize = SHARED_PAGES + SPACES * (PAGES - SHARED_PAGES);
const VA: u64 = 0x4000_0000;
const REGION: u64 = 2 << 20;

/// Three upper tables for each process.
const UPPER: u64 = 0x20_0000;
/// For each vCPU: what it has for itself, and at the end the stack of its kernel.
const OWN: u64 = 0x24_0000;
const OWN_SIZE: u64 = 0x4000;
const USER_STACKS: u64 = 0x28_0000;
const EXPECTED: u64 = 0x2a_0000;
const EXPECTED_SIZE: u64 = 16;
const SCRIPT: u64 = 0x2c_0000;
const SCRIPT_SIZE: usize = 0x2_0000;
const FRAMES: u64 = 0x30_0000;
/// What the guest copies from.
const IMAGES: u64 = 0x80_0000;

// In a vCPU's own pages.
const SPACE: i32 = 0;
const LEFT: i32 = 4;
/// A byte for each process: its entries have to go before it runs again.
const LATER: i32 = 8;
const ROOTS: i32 = 0x20;
const DESCRIPTOR: i32 = 0x60;
const USER_STACK: i32 = 0x70;
const SEED: i32 = 0x78;
const TASK: i32 = 0x200;
const DESCRIPTORS: i32 = 0x300;
const POINTER: i32 = 0x380;
const SELECTOR: u16 = 0x30;

const READY: u64 = word(0);
const LOCK: u64 = word(1);
/// Of the fault: CR2, the error code and the process.
const FAULT: u64 = word(2);
/// Where the interrupt's order is.
const ORDER: u64 = word(3);
const ANSWERS: u64 = word(4);
/// How many reads each disk has done.
const READ: [u64; DISKS] = [word(6), word(7)];
/// How often something was wrong; then of the first time what was called, what it said, what it should have, and the process.
const BAD: u64 = word(8);
/// Vector, error code, RIP and CR2 of an exception that nothing here may raise.
const ASTRAY: u64 = word(9);

const DISKS: usize = 2;
const SHOOT: u8 = 0x52;
const LEAVE: u8 = 0x53;
const OVER: u8 = 0x54;
/// A fault's number of the vCPU goes there, and the script is written.
const PAGER: u32 = 0x74;
/// The number of a read.
const DISK: u32 = 0x78;

const PRESENT: u64 = 1;
const ACCESSED: u64 = 0x20;
const DIRTY: u64 = 0x40;

// Where a page has what. The first three bytes end the instruction that the page before began.
const NUMBER: usize = 8;
const FUNCTION: usize = 64;
const DIRECT: usize = 128;
const INDIRECT: usize = 192;
const ACROSS: usize = 4093;
/// How many pages a walk goes through.
const STEPS: u32 = 16;

// What a script is made of. Words of 64 bits.
const DONE: u64 = 0;
/// Address, value.
const STORE: u64 = 1;
/// To, from.
const COPY: u64 = 2;
/// Address.
const CLEAR: u64 = 3;
/// How, which process, how many addresses, and these.
const DROP: u64 = 4;
/// Its number.
const START: u64 = 5;
/// Address, value.
const WAIT: u64 = 6;

const BY_INVLPG: u64 = 0;
const BY_CR3: u64 = 1;
const BY_PCID: u64 = 2;

/// Numbers from a seed: SplitMix64, by Sebastiano Vigna, in the public domain.
#[derive(Clone)]
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let z = (self.0 ^ self.0 >> 30).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        let z = (z ^ z >> 27).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ z >> 31
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() >> 32) as usize % n
    }
    fn percent(&mut self, p: usize) -> bool {
        self.below(100) < p
    }
    fn of<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len())]
    }
}

// ---- files

fn file(space: usize, page: usize) -> usize {
    if page < SHARED_PAGES { page } else { page + space * (PAGES - SHARED_PAGES) }
}

fn address(page: usize) -> u64 {
    VA + (page / REGION_PAGES) as u64 * REGION + (page % REGION_PAGES) as u64 * PAGE
}

struct Files {
    numbers: Vec<u32>,
    pages: Vec<Vec<u8>>,
    /// Where a page's jumps go, by its file: direct and indirect.
    next: Vec<[usize; 2]>,
}

impl Files {
    fn new(r: &mut Random) -> Files {
        let numbers: Vec<u32> = (0..FILES).map(|_| r.next() as u32).collect();
        let next: Vec<[usize; 2]> = (0..FILES).map(|_| [r.below(PAGES), r.below(PAGES)]).collect();
        let pages = (0..FILES).map(|f| Files::page(f, numbers[f], next[f])).collect();
        Files { numbers, pages, next }
    }

    fn page(file: usize, number: u32, next: [usize; 2]) -> Vec<u8> {
        let page = if file < SHARED_PAGES { file } else { SHARED_PAGES + (file - SHARED_PAGES) % (PAGES - SHARED_PAGES) };
        // Whoever runs what isn't there gets a breakpoint.
        let mut bytes = vec![0xcc; PAGE as usize];
        let n = number.to_le_bytes();
        bytes[..3].copy_from_slice(&[n[2], n[3], 0xc3]);
        bytes[NUMBER..NUMBER + 4].copy_from_slice(&n);
        bytes[FUNCTION..FUNCTION + 6].copy_from_slice(&[0xb8, n[0], n[1], n[2], n[3], 0xc3]);
        bytes[ACROSS..].copy_from_slice(&[0xb8, n[0], n[1]]);
        for (at, to, direct) in [(DIRECT, next[0], true), (INDIRECT, next[1], false)] {
            let code = assemble(64, address(page) + at as u64, |a| {
                let mut end = a.create_label();
                a.add(eax, number as i32)?;
                a.dec(ecx)?;
                a.jz(end)?;
                if direct {
                    a.jmp(address(to) + DIRECT as u64)?;
                } else {
                    a.mov(edx, (address(to) + INDIRECT as u64) as u32)?;
                    a.jmp(rdx)?;
                }
                a.set_label(&mut end)?;
                a.ret()
            });
            assert!(code.len() <= 64);
            bytes[at..at + code.len()].copy_from_slice(&code);
        }
        bytes
    }

    /// What a process gets from a page: its number, the sums of the two walks that begin there, and the number of the instruction that
    /// ends in the next page.
    fn expected(&self, space: usize, page: usize) -> [u32; 4] {
        let walk = |which: usize| {
            let (mut sum, mut at) = (0u32, page);
            for _ in 0..STEPS {
                sum = sum.wrapping_add(self.numbers[file(space, at)]);
                at = self.next[file(space, at)][which];
            }
            sum
        };
        let number = self.numbers[file(space, page)];
        let after = if page % REGION_PAGES == REGION_PAGES - 1 { number } else { self.numbers[file(space, page + 1)] };
        [number, walk(0), walk(1), number & 0xffff | after & 0xffff_0000]
    }
}

// ---- what the kernel does

#[derive(Clone, Debug, PartialEq, Eq)]
enum Use {
    Free,
    /// A file's page, and who maps it.
    File(usize, Vec<(usize, usize)>),
    /// A process's page table for a region.
    Table(usize, usize),
}

#[derive(Clone, Copy, Debug, Default)]
struct Counts {
    faults: u64,
    again: u64,
    reads: u64,
    copies: u64,
    dropped: u64,
    tables: u64,
}

struct Read {
    disk: usize,
    file: usize,
    to: u64,
    /// The bytes that are written at once.
    piece: usize,
}

struct Pager {
    random: Random,
    files: Arc<Files>,
    uses: Vec<Use>,
    /// The last is used first.
    free: Vec<usize>,
    /// The frame of a file's page.
    cached: BTreeMap<usize, usize>,
    tables: [[Option<usize>; REGIONS]; SPACES],
    /// Of which processes entries were cached in a vCPU's TLB isn't known, so all are told about each.
    reads: Vec<Option<Read>>,
    started: [u64; DISKS],
    counts: Counts,
}

fn frame_at(frame: usize) -> u64 {
    FRAMES + frame as u64 * PAGE
}

fn upper(space: usize, level: usize) -> u64 {
    UPPER + (3 * space + level) as u64 * PAGE
}

/// Where the directory's entry for a region is.
fn directory(space: usize, region: usize) -> u64 {
    upper(space, 2) + 8 * region as u64
}

fn cr3_of(cpu: usize, space: usize) -> u64 {
    upper(space, 0) | (1 + (cpu * 3 + space) % 11) as u64
}

impl Pager {
    fn new(random: Random, files: Arc<Files>, frames: usize) -> Pager {
        Pager {
            random,
            files,
            uses: vec![Use::Free; frames],
            free: (0..frames).collect(),
            cached: BTreeMap::new(),
            tables: [[None; REGIONS]; SPACES],
            reads: Vec::new(),
            started: [0; DISKS],
            counts: Counts::default(),
        }
    }

    fn entry(&self, space: usize, page: usize) -> Option<u64> {
        self.tables[space][page / REGION_PAGES].map(|t| frame_at(t) + 8 * (page % REGION_PAGES) as u64)
    }

    fn is_mapped(&self, space: usize, page: usize) -> bool {
        self.cached.get(&file(space, page)).is_some_and(|&f| matches!(&self.uses[f], Use::File(_, who) if who.contains(&(space, page))))
    }

    /// Takes so many frames from their owners, but none that is needed now.
    fn reclaim(&mut self, count: usize, keep: &[usize], script: &mut Vec<u64>) {
        let mut victims: Vec<usize> = (0..self.uses.len()).filter(|f| self.uses[*f] != Use::Free && !keep.contains(f)).collect();
        let mut lost: BTreeMap<usize, Vec<u64>> = BTreeMap::new();
        for _ in 0..count.min(victims.len()) {
            let frame = victims.swap_remove(self.random.below(victims.len()));
            match std::mem::replace(&mut self.uses[frame], Use::Free) {
                Use::Free => continue,
                Use::File(file, who) => {
                    self.cached.remove(&file);
                    for (space, page) in who {
                        let entry = self.entry(space, page).expect("a page that is mapped has a table");
                        script.extend([STORE, entry, 0]);
                        lost.entry(space).or_default().push(address(page));
                    }
                }
                Use::Table(space, region) => {
                    self.counts.tables += 1;
                    self.tables[space][region] = None;
                    script.extend([STORE, directory(space, region), 0]);
                    let gone = lost.entry(space).or_default();
                    // Any address does for the directory's entry, one that the table maps or not.
                    gone.push(address(region * REGION_PAGES) + PAGE * REGION_PAGES as u64);
                    for uses in &mut self.uses {
                        if let Use::File(_, who) = uses {
                            who.retain(|&(s, page)| {
                                let goes = s == space && page / REGION_PAGES == region;
                                if goes {
                                    gone.push(address(page));
                                }
                                !goes
                            });
                        }
                    }
                }
            }
            self.free.push(frame);
            self.counts.dropped += 1;
        }
        for (space, addresses) in lost {
            script.extend([DROP, self.random.of(&[BY_INVLPG, BY_INVLPG, BY_CR3, BY_PCID]), space as u64, addresses.len() as u64]);
            script.extend(addresses);
        }
    }

    /// What the guest does about a fault.
    fn fault(&mut self, space: usize, page: usize) -> Vec<u64> {
        self.counts.faults += 1;
        let mut script = Vec::new();
        if self.is_mapped(space, page) {
            // Somebody else has seen to it.
            self.counts.again += 1;
            return vec![DONE];
        }
        let mut wanted = vec![page];
        for _ in 0..self.random.below(4) {
            let other = page / REGION_PAGES * REGION_PAGES + self.random.below(REGION_PAGES);
            if !wanted.contains(&other) && !self.is_mapped(space, other) {
                wanted.push(other);
            }
        }
        let region = page / REGION_PAGES;
        let missing = wanted.iter().filter(|p| !self.cached.contains_key(&file(space, **p))).count();
        let need = missing + usize::from(self.tables[space][region].is_none());
        if self.free.len() < need {
            let mut keep: Vec<usize> = wanted.iter().filter_map(|p| self.cached.get(&file(space, *p)).copied()).collect();
            keep.extend(self.tables[space][region]);
            let more = self.random.below(12);
            self.reclaim(need + more, &keep, &mut script);
        }
        let mut waits = false;
        let table = match self.tables[space][region] {
            Some(table) => table,
            None => {
                let table = self.take();
                self.uses[table] = Use::Table(space, region);
                self.tables[space][region] = Some(table);
                script.extend([CLEAR, frame_at(table)]);
                script.extend([STORE, directory(space, region), frame_at(table) | 7]);
                table
            }
        };
        let mut entries = Vec::new();
        for page in wanted {
            let file = file(space, page);
            let frame = match self.cached.get(&file) {
                Some(&frame) => frame,
                None => {
                    let frame = self.take();
                    if self.random.percent(75) {
                        let disk = self.random.below(DISKS);
                        script.extend([START, self.reads.len() as u64]);
                        self.reads.push(Some(Read { disk, file, to: frame_at(frame), piece: self.random.of(&[512, 1024, 4096]) }));
                        self.started[disk] += 1;
                        self.counts.reads += 1;
                        waits = true;
                    } else {
                        script.extend([COPY, frame_at(frame), IMAGES + PAGE * file as u64]);
                        self.counts.copies += 1;
                    }
                    self.uses[frame] = Use::File(file, Vec::new());
                    self.cached.insert(file, frame);
                    frame
                }
            };
            let Use::File(_, who) = &mut self.uses[frame] else { unreachable!("a cached page is a file's") };
            who.push((space, page));
            // Without these the vCPU sets them itself, in a table that may be on its way out.
            let set = self.random.of(&[0, ACCESSED, ACCESSED | DIRTY]);
            entries.extend([STORE, frame_at(table) + 8 * (page % REGION_PAGES) as u64, frame_at(frame) | 7 | set]);
        }
        if waits {
            for (at, count) in READ.iter().zip(self.started) {
                script.extend([WAIT, *at, count]);
            }
        }
        script.extend(entries);
        script.push(DONE);
        script
    }

    fn take(&mut self) -> usize {
        // Mostly the one that was given up last, whose old contents somebody may still have.
        let at = if self.random.percent(80) { self.free.len() - 1 } else { self.random.below(self.free.len()) };
        self.free.remove(at)
    }

    /// What the guest's memory should hold in the end.
    fn compare(&self, g: &Guest) -> String {
        let mut wrong = String::new();
        let mut bytes = vec![0; PAGE as usize];
        for (frame, uses) in self.uses.iter().enumerate() {
            g.ram.read(frame_at(frame), &mut bytes).expect("in RAM");
            let right = match uses {
                Use::Free => continue,
                Use::File(file, _) => bytes == self.files.pages[*file],
                Use::Table(space, region) => (0..512).all(|i| {
                    let page = region * REGION_PAGES + i;
                    let has = u64::from_le_bytes(bytes[8 * i..8 * i + 8].try_into().expect("eight")) & !(ACCESSED | DIRTY);
                    let mapped = i < REGION_PAGES && self.is_mapped(*space, page);
                    has == if mapped { frame_at(self.cached[&file(*space, page)]) | 7 } else { 0 }
                }),
            };
            if !right {
                let _ = writeln!(wrong, "  frame {frame} isn't what it was made: {uses:?}");
            }
        }
        for (file, page) in self.files.pages.iter().enumerate() {
            g.ram.read(IMAGES + PAGE * file as u64, &mut bytes).expect("in RAM");
            if bytes != *page {
                let _ = writeln!(wrong, "  somebody wrote to the image of file {file}");
            }
        }
        wrong
    }
}

// ---- the guest

/// What a [`DROP`] asks for, whose words after the first rsi has. Changes rax, rcx, rdx and rsi.
fn drop_entries(a: &mut CodeAssembler, begin: &mut CodeLabel) -> Asm {
    let [mut later, mut each, mut one, mut by_pcid, mut none] = std::array::from_fn(|_| a.create_label());
    a.set_label(begin)?;
    a.mov(ecx, dword_ptr(rsi + 8))?;
    a.cmp(ecx, dword_ptr(r13 + SPACE))?;
    a.jne(later)?;
    a.cmp(dword_ptr(rsi), BY_INVLPG as i32)?;
    a.je(each)?;
    a.cmp(dword_ptr(rsi), BY_PCID as i32)?;
    a.je(by_pcid)?;
    a.mov(rax, qword_ptr(r13 + rcx * 8 + ROOTS))?;
    a.mov(cr3, rax)?;
    a.ret()?;
    a.set_label(&mut by_pcid)?;
    a.mov(rax, qword_ptr(r13 + rcx * 8 + ROOTS))?;
    a.and(eax, 0xfff)?;
    a.mov(qword_ptr(r13 + DESCRIPTOR), rax)?;
    a.mov(qword_ptr(r13 + DESCRIPTOR + 8), 0)?;
    a.mov(edx, 1)?;
    a.invpcid(rdx, xmmword_ptr(r13 + DESCRIPTOR))?;
    a.ret()?;
    a.set_label(&mut later)?;
    a.mov(byte_ptr(r13 + rcx + LATER), 1)?;
    a.ret()?;
    a.set_label(&mut each)?;
    a.mov(rcx, qword_ptr(rsi + 16))?;
    a.add(rsi, 24)?;
    a.set_label(&mut one)?;
    a.test(rcx, rcx)?;
    a.jz(none)?;
    a.mov(rax, qword_ptr(rsi))?;
    a.invlpg(byte_ptr(rax))?;
    a.add(rsi, 8)?;
    a.dec(rcx)?;
    a.jmp(one)?;
    a.set_label(&mut none)?;
    a.ret()
}

/// Does what the script says, with the lock. Changes rax, rcx, rdx, rsi, rdi and rbx.
fn act(a: &mut CodeAssembler, cpus: usize, begin: &mut CodeLabel, drop_all: CodeLabel) -> Asm {
    let [mut next, mut store, mut copy, mut clear, mut shoot, mut start, mut wait, mut answers, mut done] =
        std::array::from_fn(|_| a.create_label());
    a.set_label(begin)?;
    a.mov(ebx, SCRIPT as u32)?;
    a.set_label(&mut next)?;
    a.mov(rax, qword_ptr(rbx))?;
    a.add(rbx, 8)?;
    for (what, label) in [(STORE, store), (COPY, copy), (CLEAR, clear), (DROP, shoot), (START, start), (WAIT, wait)] {
        a.cmp(eax, what as i32)?;
        a.je(label)?;
    }
    a.jmp(done)?;

    a.set_label(&mut store)?;
    a.mov(rdi, qword_ptr(rbx))?;
    a.mov(rax, qword_ptr(rbx + 8))?;
    // As the CPU may be about to set bits in it.
    a.xchg(qword_ptr(rdi), rax)?;
    a.add(rbx, 16)?;
    a.jmp(next)?;

    a.set_label(&mut copy)?;
    a.mov(rdi, qword_ptr(rbx))?;
    a.mov(rsi, qword_ptr(rbx + 8))?;
    a.mov(ecx, PAGE as i32 / 8)?;
    a.rep().movsq()?;
    a.add(rbx, 16)?;
    a.jmp(next)?;

    a.set_label(&mut clear)?;
    a.mov(rdi, qword_ptr(rbx))?;
    a.xor(eax, eax)?;
    a.mov(ecx, PAGE as i32 / 8)?;
    a.rep().stosq()?;
    a.add(rbx, 8)?;
    a.jmp(next)?;

    a.set_label(&mut shoot)?;
    a.mov(dword_ptr(ANSWERS), 0)?;
    a.mov(qword_ptr(ORDER), rbx)?;
    if cpus > 1 {
        a.mov(esi, APIC as u32)?;
        icr(a, 0, 0xc_4000 | u32::from(SHOOT))?;
    }
    a.mov(rsi, rbx)?;
    a.call(drop_all)?;
    a.set_label(&mut answers)?;
    a.pause()?;
    a.cmp(dword_ptr(ANSWERS), cpus as i32 - 1)?;
    a.jne(answers)?;
    a.mov(rax, qword_ptr(rbx + 16))?;
    a.lea(rbx, qword_ptr(rbx + rax * 8 + 24))?;
    a.jmp(next)?;

    a.set_label(&mut start)?;
    a.mov(eax, dword_ptr(rbx))?;
    a.mov(dx, DISK)?;
    a.out(dx, eax)?;
    a.add(rbx, 8)?;
    a.jmp(next)?;

    let mut reads = a.create_label();
    a.set_label(&mut wait)?;
    a.mov(rdi, qword_ptr(rbx))?;
    a.mov(rax, qword_ptr(rbx + 8))?;
    a.set_label(&mut reads)?;
    a.pause()?;
    a.cmp(qword_ptr(rdi), rax)?;
    a.jne(reads)?;
    a.add(rbx, 16)?;
    a.jmp(next)?;
    a.set_label(&mut done)?;
    a.ret()
}

/// User mode: calls pages at random. r13 is the vCPU's own page, r14 its random number, r12 the process.
fn user(a: &mut CodeAssembler, next: &mut CodeLabel) -> Asm {
    let [mut check, mut read, mut call, mut direct, mut indirect, mut across, mut write, mut patch] =
        std::array::from_fn(|_| a.create_label());
    a.set_label(next)?;
    a.dec(dword_ptr(r13 + LEFT))?;
    let mut goes_on = a.create_label();
    a.jnz(goes_on)?;
    a.int(i32::from(OVER))?;
    a.set_label(&mut goes_on)?;
    // Xorshift64, by George Marsaglia.
    for (left, by) in [(true, 13), (false, 7), (true, 17)] {
        a.mov(rax, r14)?;
        if left {
            a.shl(rax, by)?
        } else {
            a.shr(rax, by)?
        }
        a.xor(r14, rax)?;
    }
    a.mov(rbx, r14)?;
    a.shr(rbx, 20)?;
    a.and(ebx, PAGES as i32 - 1)?;
    // The address, and what is expected of it.
    a.mov(edi, ebx)?;
    a.shr(edi, REGION_PAGES.trailing_zeros())?;
    a.shl(edi, REGION.trailing_zeros())?;
    a.mov(eax, ebx)?;
    a.and(eax, REGION_PAGES as i32 - 1)?;
    a.shl(eax, 12)?;
    a.lea(edi, dword_ptr(rdi + rax + VA as i32))?;
    a.mov(ebp, r12d)?;
    a.imul_3(ebp, ebp, PAGES as i32)?;
    a.add(ebp, ebx)?;
    a.shl(ebp, EXPECTED_SIZE.trailing_zeros())?;
    a.add(ebp, EXPECTED as i32)?;
    a.mov(rsi, r14)?;
    a.shr(rsi, 40)?;
    a.and(esi, 63)?;
    // One of 64 goes to another process.
    let mut stays = a.create_label();
    a.jnz(stays)?;
    a.mov(rax, r14)?;
    a.shr(rax, 50)?;
    a.and(eax, SPACES as i32 - 1)?;
    a.int(i32::from(LEAVE))?;
    a.jmp(*next)?;
    a.set_label(&mut stays)?;
    a.and(esi, 7)?;
    for (n, label) in [(1, call), (2, direct), (3, indirect), (4, across), (5, write), (6, patch), (7, call)] {
        a.cmp(esi, n)?;
        a.je(label)?;
    }

    a.set_label(&mut read)?;
    a.mov(edx, dword_ptr(rbp))?;
    a.mov(eax, dword_ptr(rdi + NUMBER as i32))?;
    a.jmp(check)?;

    a.set_label(&mut patch)?;
    a.mov(eax, dword_ptr(rbp))?;
    a.mov(dword_ptr(rdi + FUNCTION as i32 + 1), eax)?;
    a.set_label(&mut call)?;
    a.add(rdi, FUNCTION as i32)?;
    a.call(rdi)?;
    a.mov(edx, dword_ptr(rbp))?;
    a.jmp(check)?;

    for (label, at, which) in [(&mut direct, DIRECT, 4), (&mut indirect, INDIRECT, 8)] {
        a.set_label(label)?;
        a.xor(eax, eax)?;
        a.mov(ecx, STEPS)?;
        a.add(rdi, at as i32)?;
        a.call(rdi)?;
        a.mov(edx, dword_ptr(rbp + which))?;
        a.jmp(check)?;
    }

    a.set_label(&mut across)?;
    a.and(ebx, REGION_PAGES as i32 - 1)?;
    a.cmp(ebx, REGION_PAGES as i32 - 1)?;
    a.je(read)?;
    a.add(rdi, ACROSS as i32)?;
    a.call(rdi)?;
    a.mov(edx, dword_ptr(rbp + 12))?;
    a.jmp(check)?;

    a.set_label(&mut write)?;
    a.mov(eax, dword_ptr(rbp))?;
    a.mov(dword_ptr(rdi + NUMBER as i32), eax)?;
    a.jmp(read)?;

    a.set_label(&mut check)?;
    a.cmp(eax, edx)?;
    a.je(*next)?;
    a.mov(ecx, 1)?;
    a.lock().xadd(dword_ptr(BAD), ecx)?;
    a.test(ecx, ecx)?;
    a.jnz(*next)?;
    a.mov(qword_ptr(BAD + 8), rdi)?;
    a.mov(dword_ptr(BAD + 16), eax)?;
    a.mov(dword_ptr(BAD + 20), edx)?;
    a.mov(dword_ptr(BAD + 24), r12d)?;
    a.mov(dword_ptr(BAD + 28), esi)?;
    a.jmp(*next)
}

const SAVED: [AsmRegister64; 11] = [rax, rbx, rcx, rdx, rsi, rdi, rbp, r8, r9, r10, r11];

fn code(a: &mut CodeAssembler, cpus: usize) -> Asm {
    let [mut over, mut shoot, mut leave, mut finished, mut page_fault, mut drops, mut acts, mut users, mut astray] =
        std::array::from_fn(|_| a.create_label());
    let mut bad = [3, 6, 8, 13].map(|vector| (vector, a.create_label()));
    a.jmp(over)?;

    a.set_label(&mut shoot)?;
    for register in SAVED {
        a.push(register)?;
    }
    a.mov(rsi, qword_ptr(ORDER))?;
    a.call(drops)?;
    a.lock().inc(dword_ptr(ANSWERS))?;
    a.mov(esi, APIC as u32)?;
    eoi(a)?;
    for register in SAVED.into_iter().rev() {
        a.pop(register)?;
    }
    a.iretq()?;

    // To the process in eax, with interrupts off: an order between these stores would be about the wrong one.
    let [mut all, mut load] = std::array::from_fn(|_| a.create_label());
    a.set_label(&mut leave)?;
    a.mov(r12d, eax)?;
    a.mov(dword_ptr(r13 + SPACE), eax)?;
    a.mov(rcx, qword_ptr(r13 + rax * 8 + ROOTS))?;
    a.cmp(byte_ptr(r13 + rax + LATER), 0)?;
    a.jne(all)?;
    a.bts(rcx, 63)?;
    a.jmp(load)?;
    a.set_label(&mut all)?;
    a.mov(byte_ptr(r13 + rax + LATER), 0)?;
    a.set_label(&mut load)?;
    a.mov(cr3, rcx)?;
    a.iretq()?;

    a.set_label(&mut page_fault)?;
    for register in SAVED {
        a.push(register)?;
    }
    let from = 8 * SAVED.len() as i32;
    a.mov(r8, qword_ptr(rsp + from))?;
    a.mov(r9, cr2)?;
    a.mov(r10, qword_ptr(rsp + from + 8))?;
    a.mov(r11d, 14)?;
    // One of the kernel's own, or not in the pages: that is the end.
    a.test(byte_ptr(rsp + from + 16), 3)?;
    a.jz(astray)?;
    a.sti()?;
    let [mut take, mut taken] = std::array::from_fn(|_| a.create_label());
    a.set_label(&mut take)?;
    a.lock().bts(dword_ptr(LOCK), 0)?;
    a.jnc(taken)?;
    a.pause()?;
    a.jmp(take)?;
    a.set_label(&mut taken)?;
    a.mov(qword_ptr(FAULT), r9)?;
    a.mov(qword_ptr(FAULT + 8), r8)?;
    a.mov(eax, dword_ptr(r13 + SPACE))?;
    a.mov(dword_ptr(FAULT + 16), eax)?;
    a.mov(dx, PAGER)?;
    a.out(dx, eax)?;
    a.cmp(dword_ptr(FAULT + 20), 0)?;
    a.jne(astray)?;
    a.call(acts)?;
    a.mov(dword_ptr(LOCK), 0)?;
    a.cli()?;
    for register in SAVED.into_iter().rev() {
        a.pop(register)?;
    }
    a.add(rsp, 8)?;
    a.iretq()?;

    for (vector, label) in &mut bad {
        a.set_label(label)?;
        let code = matches!(vector, 8 | 13);
        a.xor(r8d, r8d)?;
        if code {
            a.pop(r8)?;
        }
        a.mov(r10, qword_ptr(rsp))?;
        a.mov(r9, cr2)?;
        a.mov(r11d, i32::from(*vector))?;
        a.jmp(astray)?;
    }
    a.set_label(&mut astray)?;
    a.mov(ecx, 1)?;
    a.lock().xadd(dword_ptr(ASTRAY + 40), ecx)?;
    a.mov(rax, r12)?;
    let mut another = a.create_label();
    a.test(ecx, ecx)?;
    a.jnz(another)?;
    for (n, register) in [r11, r8, r10, r9, rax].into_iter().enumerate() {
        a.mov(qword_ptr(ASTRAY + 8 * n as u64), register)?;
    }
    a.set_label(&mut another)?;
    exit(a)?;

    drop_entries(a, &mut drops)?;
    act(a, cpus, &mut acts, drops)?;

    // It still answers the others.
    a.set_label(&mut finished)?;
    a.sti()?;
    finish(a, cpus)?;

    user(a, &mut users)?;

    a.set_label(&mut over)?;
    let mut other = a.create_label();
    a.test(r15, r15)?;
    a.jnz(other)?;
    gate(a, SHOOT, shoot, 0)?;
    gate(a, LEAVE, leave, 3)?;
    gate(a, OVER, finished, 3)?;
    gate(a, 14, page_fault, 0)?;
    for (vector, label) in bad {
        gate(a, vector, label, 0)?;
    }
    a.set_label(&mut other)?;
    a.mov(r13d, r15d)?;
    a.shl(r13d, OWN_SIZE.trailing_zeros())?;
    a.add(r13d, OWN as i32)?;
    a.mov(rsp, qword_ptr(r13 + TASK + 4))?;
    a.lgdt(tbyte_ptr(r13 + POINTER))?;
    a.mov(eax, i32::from(SELECTOR))?;
    a.ltr(ax)?;
    a.mov(rax, cr4)?;
    a.or(rax, cr4::PCIDE as i32)?;
    a.mov(cr4, rax)?;
    a.mov(rax, qword_ptr(r13 + ROOTS))?;
    a.mov(cr3, rax)?;
    a.xor(r12d, r12d)?;
    a.mov(r14, qword_ptr(r13 + SEED))?;
    meet(a, READY, cpus)?;
    a.push(i32::from(UDATA))?;
    a.push(qword_ptr(r13 + USER_STACK))?;
    // RFLAGS, with interrupts on.
    a.push(0x202)?;
    a.push(i32::from(UCODE))?;
    a.lea(rax, qword_ptr(users))?;
    a.push(rax)?;
    a.iretq()
}

/// How a seed's guest is made.
#[derive(Clone, Copy, Debug)]
struct Setup {
    cpus: usize,
    frames: usize,
    code_cache: u32,
}

/// Runs a guest, and says what was wrong.
fn run(seed: u64, mode: Mode, setup: Setup, sums: &mut Counts, evictions: &mut u64) -> Option<String> {
    let calls = if full() { MANY_CALLS } else { times(CALLS) };
    let mut r = Random(seed);
    let files = Arc::new(Files::new(&mut r));
    let pager = Arc::new(Mutex::new(Pager::new(r.clone(), files.clone(), setup.frames)));
    let mut g = smp(mode, Size { cpus: setup.cpus, ram: RAM_SIZE, code_cache: setup.code_cache }, |a| code(a, setup.cpus));
    g.patience = Duration::from_secs(300);
    for space in 0..SPACES {
        g.word(upper(space, 0), upper(space, 1) | 7);
        g.word(upper(space, 1), LARGE | 7);
        g.word(upper(space, 1) + 8, upper(space, 2) | 7);
        g.word(upper(space, 1) + 0x18, DEVICES | 3);
        for page in 0..PAGES {
            let at = EXPECTED + EXPECTED_SIZE * (space * PAGES + page) as u64;
            let words = files.expected(space, page).iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>();
            g.ram.write(at, &words).expect("in RAM");
        }
    }
    for (file, page) in files.pages.iter().enumerate() {
        g.ram.write(IMAGES + PAGE * file as u64, page).expect("in RAM");
    }
    for cpu in 0..setup.cpus {
        let own = OWN + OWN_SIZE * cpu as u64;
        g.word(own + SPACE as u64, u64::from(calls) << 32);
        (0..SPACES).for_each(|space| g.word(own + ROOTS as u64 + 8 * space as u64, cr3_of(cpu, space)));
        g.word(own + USER_STACK as u64, USER_STACKS + OWN_SIZE * (cpu + 1) as u64);
        g.word(own + SEED as u64, r.next() | 1);
        g.word(own + TASK as u64 + 4, own + OWN_SIZE);
        (0..6).for_each(|n| g.word(own + DESCRIPTORS as u64 + 8 * n, g.peek(GDT + 8 * n)));
        g.word(own + DESCRIPTORS as u64 + u64::from(SELECTOR), 0x0000_8900_0000_0067 | (own + TASK as u64) << 16);
        g.ram.write(own + POINTER as u64, &0x3fu16.to_le_bytes()).expect("in RAM");
        g.word(own + POINTER as u64 + 2, own + DESCRIPTORS as u64);
    }

    let (to_disk, orders): (Vec<_>, Vec<_>) = (0..DISKS).map(|_| mpsc::channel::<Read>()).unzip();
    let to_disk = Mutex::new(Some(to_disk));
    let machine = Arc::downgrade(&g.machine);
    let wrote = move |ram: &GuestRam, at: u64, bytes: &[u8]| {
        ram.write(at, bytes).expect("in RAM");
        if let Some(machine) = machine.upgrade() {
            machine.ram_written(at, bytes.len() as u64);
        }
    };
    let hook = {
        let (pager, ram, wrote) = (pager.clone(), g.ram.clone(), wrote.clone());
        move |port: u32, value: u32| {
            if port == DISK {
                let read = pager.lock().expect("no panic").reads.get_mut(value as usize).and_then(Option::take);
                if let (Some(read), Some(to)) = (read, &*to_disk.lock().expect("no panic")) {
                    // One that has ended has no use for it.
                    let _ = to[read.disk].send(read);
                }
            } else if port == PAGER {
                let mut fault = [0; 24];
                ram.read(FAULT, &mut fault).expect("in RAM");
                let word = |n: usize| u64::from_le_bytes(fault[8 * n..8 * n + 8].try_into().expect("eight"));
                let at = word(0).wrapping_sub(VA);
                let (region, page) = ((at / REGION) as usize, (at % REGION / PAGE) as usize);
                let space = word(2) as u32 as usize;
                if region >= REGIONS || page >= REGION_PAGES || space >= SPACES || word(1) & PRESENT != 0 {
                    wrote(&ram, FAULT + 20, &1u32.to_le_bytes());
                    return;
                }
                let script = pager.lock().expect("no panic").fault(space, region * REGION_PAGES + page);
                let bytes: Vec<u8> = script.iter().flat_map(|w| w.to_le_bytes()).collect();
                assert!(bytes.len() <= SCRIPT_SIZE);
                wrote(&ram, SCRIPT, &bytes);
            }
        }
    };
    assert!(g.ports.hook.set(Box::new(hook)).is_ok());
    let over = AtomicU64::new(0);
    let (ran, late) = std::thread::scope(|scope| {
        for (disk, orders) in orders.into_iter().enumerate() {
            let (files, ram, wrote, over) = (&files, &g.ram, wrote.clone(), &over);
            scope.spawn(move || {
                let mut done = 0u64;
                while over.load(Ordering::Relaxed) == 0 {
                    let Ok(read) = orders.recv_timeout(Duration::from_millis(20)) else { continue };
                    for (i, piece) in files.pages[read.file].chunks(read.piece).enumerate() {
                        wrote(ram, read.to + (i * read.piece) as u64, piece);
                    }
                    done += 1;
                    wrote(ram, READ[disk], &done.to_le_bytes());
                }
            });
        }
        let ran = g.run_or_stop(|| ());
        over.store(1, Ordering::Relaxed);
        ran
    });

    let pager = pager.lock().expect("no panic");
    let c = pager.counts;
    for (sum, n) in [
        (&mut sums.faults, c.faults),
        (&mut sums.again, c.again),
        (&mut sums.reads, c.reads),
        (&mut sums.copies, c.copies),
        (&mut sums.dropped, c.dropped),
        (&mut sums.tables, c.tables),
    ] {
        *sum += n;
    }
    *evictions += (0..setup.cpus).map(|cpu| g.machine.counters(cpu).evictions).sum::<u64>();
    let mut wrong = String::new();
    if late {
        let left: Vec<_> = (0..setup.cpus).map(|cpu| g.peek(OWN + OWN_SIZE * cpu as u64) >> 32).collect();
        let _ =
            writeln!(wrong, "  it hangs, or is slow: {left:?} calls of {calls} left, lock {}, answers {}", g.peek(LOCK), g.peek(ANSWERS));
    }
    if g.peek(BAD) as u32 != 0 {
        let (values, whose) = (g.peek(BAD + 16), g.peek(BAD + 24));
        let _ = writeln!(
            wrong,
            "  {} wrong answers, first {:x} instead of {:x} from {:x} in process {}, call {}",
            g.peek(BAD) as u32,
            values as u32,
            values >> 32,
            g.peek(BAD + 8),
            whose as u32,
            whose >> 32
        );
    }
    if g.peek(ASTRAY + 40) != 0 {
        let [vector, code, rip, address, space] = [0, 8, 16, 24, 32].map(|n| g.peek(ASTRAY + n));
        let _ = writeln!(wrong, "  exception {vector}, error {code:x}, at {rip:x}, CR2 {address:x}, process {space}");
    } else if !late {
        wrong += &pager.compare(&g);
    }
    if !ran.ends.iter().all(|e| *e == End::Stopped) {
        let _ = writeln!(wrong, "  ended with {:x?}", ran.ends);
    }
    (!wrong.is_empty()).then_some(wrong)
}

fn number(name: &str) -> Option<u64> {
    std::env::var(name).ok()?.parse().ok()
}

#[test]
fn with_too_little_memory_every_page_is_its_own() {
    let first = number("SIMEE_X86_PRESSURE_SEED").unwrap_or(1);
    let seeds = number("SIMEE_X86_PRESSURE_SEEDS").unwrap_or(if full() { MANY_SEEDS } else { SEEDS });
    let (mut sums, mut evictions, mut failed, mut ran) = (Counts::default(), 0, 0, 0);
    let mut wrong = String::new();
    'seeds: for seed in first..first + seeds {
        let mut r = Random(!seed);
        let most = if full() { &[4, 4, 4, 2, 1][..] } else { &[2, 4, 1] };
        let setup =
            Setup { cpus: r.of(most), frames: r.of(&[48, 80, 128, 200]), code_cache: r.of(&[64 << 10, 128 << 10, 256 << 10, 8 << 20]) };
        for mode in modes() {
            // Past the test's own standard error, which is lost with the process.
            let _ = writeln!(std::io::stderr(), "pressure: seed {seed}, {mode:?}, {setup:?}");
            ran += 1;
            if let Some(what) = run(seed, mode, setup, &mut sums, &mut evictions) {
                let _ = writeln!(wrong, "seed {seed}, {mode:?}, {setup:?}\n{what}");
                failed += 1;
            }
            if failed == 2 {
                break 'seeds;
            }
        }
    }
    println!("{ran} guests, {sums:?}, {evictions} evictions");
    assert!(failed == 0, "{failed} of {ran} guests were wrong\n{wrong}");
    // Without these the test would be about nothing.
    if (first, seeds) == (1, SEEDS) {
        assert!(sums.reads > 1000 && sums.copies > 100 && sums.dropped > 1000 && sums.tables > 100, "{sums:?}");
        assert!(!engines().contains(&Engine::Translate) || evictions > 0);
    }
}
