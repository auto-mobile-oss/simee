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
//! **Every answer is known**, whatever falls between what: a file's page has a number, functions that return it or go on into other pages
//! by direct and indirect jumps, and an instruction with half of itself in the next page. User mode calls these at random, reads the
//! number, and writes a constant of the page's, as data or in an instruction, where it is already. So a number or a constant that isn't
//! the page's comes from an old block, an old translation, or a store that went to a frame's next owner. In the end all frames and page
//! tables are compared with what they have to hold.
//!
//! Sometimes user mode asks for a change, which other vCPUs run into:
//!
//! - an address moves to another file, whose page has other numbers and jumps elsewhere. The old file's page stays in memory with its
//!   blocks, so an old translation still leads to code that nobody has taken away;
//! - a file's page gets another number where it is, from a disk or a vCPU, and nobody drops a translation. An old block may then be one
//!   that the cache has retired, and that no store finds any more.
//!
//! Each process counts its changes before and after one. An answer from while that count was odd or went on isn't looked at, and who sees
//! a new count serializes before it runs the new code (SDM 10.1.3). All of a page's versions have the same instructions at the same
//! places, so a vCPU may be anywhere in one when it changes.
//!
//! Some guests have enough memory for everything, so that the changes are nearly all that happens.
//!
//! It is for what goes wrong when all of this comes together: old translations, jumps that outlive them, stores and devices' writes that
//! leave a block. It doesn't find every mistake with one block. A vCPU's store to a page whose blocks were just retired is rare here (321
//! in 45 guests), and so is a store while its page is being translated or by a block that is forgotten: `coherence.rs` has tests that do nothing
//! else (`smc_of_untold_blocks`, `smc_of_forgotten_blocks`, `smc_rewritten`).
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
/// In a [`full`] run. `scripts/x86-coherence-mistakes.sh` gives it ten minutes, and the nightly asks for more.
const MANY_SEEDS: u64 = 8;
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
/// What the processes' pages are at first. The others of a page's [`VERSIONS`] come after all of these.
const BASES: usize = SHARED_PAGES + SPACES * (PAGES - SHARED_PAGES);
const VERSIONS: usize = 2;
const FILES: usize = BASES * VERSIONS;
/// For all files and page tables.
const ENOUGH_FRAMES: usize = FILES + SPACES * REGIONS;
const VA: u64 = 0x4000_0000;
const REGION: u64 = 2 << 20;

/// Three upper tables for each process.
const UPPER: u64 = 0x20_0000;
/// For each vCPU: what it has for itself, and at the end the stack of its kernel.
const OWN: u64 = 0x24_0000;
const OWN_SIZE: u64 = 0x4000;
const USER_STACKS: u64 = 0x28_0000;
const EXPECTED: u64 = 0x2a_0000;
const EXPECTED_SIZE: u64 = 32;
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
/// The count of changes that it last serialized for.
const SEEN: i32 = 0x10;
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
/// Of the fault: CR2, the error code, or [`CHANGE`], and the process.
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

/// By process: the changes of its pages, twice, and one more during one.
const CHANGES: u64 = word(16);
const EACH: u64 = word(1) - word(0);

const DISKS: usize = 2;
const SHOOT: u8 = 0x52;
const LEAVE: u8 = 0x53;
const OVER: u8 = 0x54;
const TURN: u8 = 0x55;
/// Not an error code that a page fault has.
const CHANGE: u64 = 0x100;
/// A fault's number of the vCPU goes there, and the script is written.
const PAGER: u32 = 0x74;
/// The number of a read.
const DISK: u32 = 0x78;
/// The changes since the last time are written: [`Pager::apply`].
const APPLY: u32 = 0x7c;

const PRESENT: u64 = 1;
const ACCESSED: u64 = 0x20;
const DIRTY: u64 = 0x40;

// Where a page has what. The first three bytes end the instruction that the page before began.
const NUMBER: usize = 8;
const CONSTANT: usize = 12;
const FUNCTION: usize = 64;
/// Where the function has the constant.
const PATCHED: usize = FUNCTION + 6;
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
const TELL: u64 = 7;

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

/// The first version of a process's page.
fn base(space: usize, page: usize) -> usize {
    if page < SHARED_PAGES { page } else { page + space * (PAGES - SHARED_PAGES) }
}

fn address(page: usize) -> u64 {
    VA + (page / REGION_PAGES) as u64 * REGION + (page % REGION_PAGES) as u64 * PAGE
}

struct Files {
    numbers: Vec<u32>,
    /// The same for all versions.
    constants: Vec<u32>,
    pages: Vec<Vec<u8>>,
    /// Where a page's jumps go, by its file: direct and indirect.
    next: Vec<[usize; 2]>,
}

impl Files {
    fn new(r: &mut Random) -> Files {
        let numbers: Vec<u32> = (0..FILES).map(|_| Files::number(r)).collect();
        let constants = (0..BASES).map(|_| r.next() as u32).collect();
        // Not to itself: that jump would be a shorter instruction.
        let next: Vec<[usize; 2]> = (0..FILES).map(|f| [0; 2].map(|_| (Files::place(f) + 1 + r.below(PAGES - 1)) % PAGES)).collect();
        let mut files = Files { numbers, constants, pages: Vec::new(), next };
        files.pages = (0..FILES).map(|f| files.page(f)).collect();
        files
    }

    /// Needs all of an instruction's four bytes, whatever it is.
    fn number(r: &mut Random) -> u32 {
        r.next() as u32 & 0x3fff_ffff | 0x4000_0000
    }

    /// Which of a process's pages it is.
    fn place(file: usize) -> usize {
        let base = file % BASES;
        if base < SHARED_PAGES { base } else { SHARED_PAGES + (base - SHARED_PAGES) % (PAGES - SHARED_PAGES) }
    }

    fn page(&self, file: usize) -> Vec<u8> {
        let (page, number, next) = (Files::place(file), self.numbers[file], self.next[file]);
        // Whoever runs what isn't there gets a breakpoint.
        let mut bytes = vec![0xcc; PAGE as usize];
        let n = number.to_le_bytes();
        let c = self.constants[file % BASES].to_le_bytes();
        bytes[..3].copy_from_slice(&[n[2], n[3], 0xc3]);
        bytes[NUMBER..NUMBER + 4].copy_from_slice(&n);
        bytes[CONSTANT..CONSTANT + 4].copy_from_slice(&c);
        // To eax and ecx.
        bytes[FUNCTION..FUNCTION + 11].copy_from_slice(&[0xb8, n[0], n[1], n[2], n[3], 0xb9, c[0], c[1], c[2], c[3], 0xc3]);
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
            assert_eq!(code.len(), if direct { 15 } else { 17 }, "every version has its instructions at the same places");
            bytes[at..at + code.len()].copy_from_slice(&code);
        }
        bytes
    }

    /// What a process gets from a page, `of` being the files of its pages: the number, the sums of the two walks that begin there, the
    /// number of the instruction that ends in the next page, and the constant.
    fn expected(&self, of: impl Fn(usize) -> usize, page: usize) -> [u32; 5] {
        let walk = |which: usize| {
            let (mut sum, mut at) = (0u32, page);
            for _ in 0..STEPS {
                sum = sum.wrapping_add(self.numbers[of(at)]);
                at = self.next[of(at)][which];
            }
            sum
        };
        let number = self.numbers[of(page)];
        let after = if page % REGION_PAGES == REGION_PAGES - 1 { number } else { self.numbers[of(page + 1)] };
        [number, walk(0), walk(1), number & 0xffff | after & 0xffff_0000, self.constants[of(page) % BASES]]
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
    moves: u64,
    rewrites: u64,
    /// Stores of vCPUs that found only retired blocks.
    after_retired: u64,
}

struct Read {
    disk: usize,
    bytes: Vec<u8>,
    to: u64,
    /// The bytes that are written at once.
    piece: usize,
}

struct Pager {
    random: Random,
    files: Files,
    versions: [[usize; PAGES]; SPACES],
    /// By process, as at [`CHANGES`].
    changes: [u64; SPACES],
    /// For [`Pager::apply`]: files whose number is new, and processes that have other answers.
    renumbered: Vec<usize>,
    changed: Vec<usize>,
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
    fn new(random: Random, files: Files, frames: usize) -> Pager {
        Pager {
            random,
            files,
            versions: [[0; PAGES]; SPACES],
            changes: [0; SPACES],
            renumbered: Vec::new(),
            changed: Vec::new(),
            uses: vec![Use::Free; frames],
            free: (0..frames).collect(),
            cached: BTreeMap::new(),
            tables: [[None; REGIONS]; SPACES],
            reads: Vec::new(),
            started: [0; DISKS],
            counts: Counts::default(),
        }
    }

    fn file(&self, space: usize, page: usize) -> usize {
        base(space, page) + BASES * self.versions[space][page]
    }

    fn entry(&self, space: usize, page: usize) -> Option<u64> {
        self.tables[space][page / REGION_PAGES].map(|t| frame_at(t) + 8 * (page % REGION_PAGES) as u64)
    }

    fn is_mapped(&self, space: usize, page: usize) -> bool {
        self.cached
            .get(&self.file(space, page))
            .is_some_and(|&f| matches!(&self.uses[f], Use::File(_, who) if who.contains(&(space, page))))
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
            self.shoot(space, addresses, script);
        }
    }

    fn shoot(&mut self, space: usize, addresses: Vec<u64>, script: &mut Vec<u64>) {
        script.extend([DROP, self.random.of(&[BY_INVLPG, BY_INVLPG, BY_CR3, BY_PCID]), space as u64, addresses.len() as u64]);
        script.extend(addresses);
    }

    /// Has a page filled, and says whether a disk does it, for [`Pager::wait`].
    fn fill(&mut self, file: usize, frame: usize, from_disk: usize, script: &mut Vec<u64>) -> bool {
        if !self.random.percent(from_disk) {
            script.extend([COPY, frame_at(frame), IMAGES + PAGE * file as u64]);
            self.counts.copies += 1;
            return false;
        }
        let disk = self.random.below(DISKS);
        script.extend([START, self.reads.len() as u64]);
        let (bytes, piece) = (self.files.pages[file].clone(), self.random.of(&[512, 1024, 4096]));
        self.reads.push(Some(Read { disk, bytes, to: frame_at(frame), piece }));
        self.started[disk] += 1;
        self.counts.reads += 1;
        true
    }

    fn wait(&self, script: &mut Vec<u64>) {
        for (at, count) in READ.iter().zip(self.started) {
            script.extend([WAIT, *at, count]);
        }
    }

    /// One of the two changes, for the process that asks or another.
    fn change(&mut self, asks: usize) -> Vec<u64> {
        let mut script = Vec::new();
        let space = if self.random.percent(75) { asks } else { self.random.below(SPACES) };
        let page = self.random.below(PAGES);
        if self.random.percent(50) {
            self.count(&[space], &mut script);
            let mut gone = Vec::new();
            for page in page..(page + 1 + self.random.below(3)).min(PAGES) {
                if self.is_mapped(space, page) {
                    let frame = self.cached[&self.file(space, page)];
                    let Use::File(_, who) = &mut self.uses[frame] else { unreachable!("a cached page is a file's") };
                    who.retain(|w| *w != (space, page));
                    script.extend([STORE, self.entry(space, page).expect("a page that is mapped has a table"), 0]);
                    gone.push(address(page));
                }
                self.versions[space][page] = (self.versions[space][page] + 1) % VERSIONS;
                self.counts.moves += 1;
            }
            if !gone.is_empty() {
                self.shoot(space, gone, &mut script);
            }
            script.push(TELL);
            self.count(&[space], &mut script);
        } else {
            let file = self.file(space, page);
            let whose: Vec<usize> = (0..SPACES).filter(|s| self.file(*s, page) == file).collect();
            self.files.numbers[file] = Files::number(&mut self.random);
            self.files.pages[file] = self.files.page(file);
            self.renumbered.push(file);
            self.counts.rewrites += 1;
            self.count(&whose, &mut script);
            script.push(TELL);
            if let Some(&frame) = self.cached.get(&file)
                && self.fill(file, frame, 50, &mut script)
            {
                self.wait(&mut script);
            }
            self.count(&whose, &mut script);
        }
        script.push(DONE);
        script
    }

    /// A change of these processes begins or ends.
    fn count(&mut self, spaces: &[usize], script: &mut Vec<u64>) {
        for &space in spaces {
            self.changes[space] += 1;
            script.extend([STORE, CHANGES + EACH * space as u64, self.changes[space]]);
            if !self.changed.contains(&space) {
                self.changed.push(space);
            }
        }
    }

    /// What to write where, now that nobody looks at the answers of the processes that change.
    fn apply(&mut self) -> Vec<(u64, Vec<u8>)> {
        let mut writes: Vec<_> =
            std::mem::take(&mut self.renumbered).into_iter().map(|f| (IMAGES + PAGE * f as u64, self.files.pages[f].clone())).collect();
        for space in std::mem::take(&mut self.changed) {
            writes.push((EXPECTED + EXPECTED_SIZE * (space * PAGES) as u64, self.answers(space)));
        }
        writes
    }

    fn answers(&self, space: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        for page in 0..PAGES {
            let words = self.files.expected(|p| self.file(space, p), page);
            bytes.extend(words.iter().flat_map(|w| w.to_le_bytes()));
            bytes.resize((page + 1) * EXPECTED_SIZE as usize, 0);
        }
        bytes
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
        let missing = wanted.iter().filter(|p| !self.cached.contains_key(&self.file(space, **p))).count();
        let need = missing + usize::from(self.tables[space][region].is_none());
        if self.free.len() < need {
            let mut keep: Vec<usize> = wanted.iter().filter_map(|p| self.cached.get(&self.file(space, *p)).copied()).collect();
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
            let file = self.file(space, page);
            let frame = match self.cached.get(&file) {
                Some(&frame) => frame,
                None => {
                    let frame = self.take();
                    waits |= self.fill(file, frame, 75, &mut script);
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
            self.wait(&mut script);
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
                    has == if mapped { frame_at(self.cached[&self.file(*space, page)]) | 7 } else { 0 }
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
    let [mut next, mut store, mut copy, mut clear, mut shoot, mut start, mut wait, mut tell, mut answers, mut done] =
        std::array::from_fn(|_| a.create_label());
    a.set_label(begin)?;
    a.mov(ebx, SCRIPT as u32)?;
    a.set_label(&mut next)?;
    a.mov(rax, qword_ptr(rbx))?;
    a.add(rbx, 8)?;
    for (what, label) in [(STORE, store), (COPY, copy), (CLEAR, clear), (DROP, shoot), (START, start), (WAIT, wait), (TELL, tell)] {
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

    a.set_label(&mut tell)?;
    a.mov(dx, APPLY)?;
    a.out(dx, eax)?;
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
    let [mut check, mut both, mut read, mut call, mut direct, mut indirect, mut across, mut write, mut patch] =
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
    // Whether its pages changed. Before anything is read of them, and so that what it runs is no older than that.
    let mut same = a.create_label();
    a.mov(eax, r12d)?;
    a.shl(eax, EACH.trailing_zeros())?;
    a.mov(r8d, dword_ptr(rax + CHANGES as i32))?;
    a.cmp(r8d, dword_ptr(r13 + SEEN))?;
    a.je(same)?;
    a.mov(dword_ptr(r13 + SEEN), r8d)?;
    a.xor(eax, eax)?;
    a.cpuid()?;
    a.set_label(&mut same)?;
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
    a.mov(dword_ptr(r13 + SEEN), -1)?;
    a.jmp(*next)?;
    a.set_label(&mut stays)?;
    // And one asks for a change.
    let mut leaves_it = a.create_label();
    a.cmp(esi, 1)?;
    a.jne(leaves_it)?;
    a.int(i32::from(TURN))?;
    a.jmp(*next)?;
    a.set_label(&mut leaves_it)?;
    a.and(esi, 7)?;
    for (n, label) in [(1, call), (2, direct), (3, indirect), (4, across), (5, write), (6, patch), (7, call)] {
        a.cmp(esi, n)?;
        a.je(label)?;
    }

    a.set_label(&mut read)?;
    a.mov(edx, dword_ptr(rbp))?;
    a.mov(eax, dword_ptr(rdi + NUMBER as i32))?;
    a.mov(ecx, dword_ptr(rdi + CONSTANT as i32))?;
    a.jmp(both)?;

    a.set_label(&mut patch)?;
    a.mov(eax, dword_ptr(rbp + 16))?;
    a.mov(dword_ptr(rdi + PATCHED as i32), eax)?;
    a.set_label(&mut call)?;
    a.add(rdi, FUNCTION as i32)?;
    a.call(rdi)?;
    a.mov(edx, dword_ptr(rbp))?;
    a.jmp(both)?;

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
    a.mov(eax, dword_ptr(rbp + 16))?;
    a.mov(dword_ptr(rdi + CONSTANT as i32), eax)?;
    a.jmp(read)?;

    a.set_label(&mut both)?;
    a.cmp(ecx, dword_ptr(rbp + 16))?;
    a.je(check)?;
    a.mov(eax, ecx)?;
    a.mov(edx, dword_ptr(rbp + 16))?;
    a.set_label(&mut check)?;
    a.cmp(eax, edx)?;
    a.je(*next)?;
    // It may have run into a change.
    a.test(r8d, 1)?;
    a.jnz(*next)?;
    a.mov(ecx, r12d)?;
    a.shl(ecx, EACH.trailing_zeros())?;
    a.cmp(r8d, dword_ptr(rcx + CHANGES as i32))?;
    a.jne(*next)?;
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
    let [mut over, mut shoot, mut leave, mut finished, mut page_fault, mut turn, mut drops, mut acts, mut users, mut astray] =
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

    // As a page fault, but with what only this has for its error code.
    a.set_label(&mut turn)?;
    a.push(0)?;
    for register in SAVED {
        a.push(register)?;
    }
    a.xor(r9d, r9d)?;
    a.mov(r8d, CHANGE as i32)?;
    a.sti()?;
    a.jmp(take)?;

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
    gate(a, TURN, turn, 3)?;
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
    let files = Files::new(&mut r);
    let pager = Pager::new(r.clone(), files, setup.frames);
    let mut g = smp(mode, Size { cpus: setup.cpus, ram: RAM_SIZE, code_cache: setup.code_cache }, |a| code(a, setup.cpus));
    g.patience = Duration::from_secs(300);
    for space in 0..SPACES {
        g.word(upper(space, 0), upper(space, 1) | 7);
        g.word(upper(space, 1), LARGE | 7);
        g.word(upper(space, 1) + 8, upper(space, 2) | 7);
        g.word(upper(space, 1) + 0x18, DEVICES | 3);
        g.ram.write(EXPECTED + EXPECTED_SIZE * (space * PAGES) as u64, &pager.answers(space)).expect("in RAM");
    }
    for (file, page) in pager.files.pages.iter().enumerate() {
        g.ram.write(IMAGES + PAGE * file as u64, page).expect("in RAM");
    }
    let pager = Arc::new(Mutex::new(pager));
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
            } else if port == APPLY {
                let writes = pager.lock().expect("no panic").apply();
                writes.iter().for_each(|(at, bytes)| wrote(&ram, *at, bytes));
            } else if port == PAGER {
                let mut fault = [0; 24];
                ram.read(FAULT, &mut fault).expect("in RAM");
                let word = |n: usize| u64::from_le_bytes(fault[8 * n..8 * n + 8].try_into().expect("eight"));
                let at = word(0).wrapping_sub(VA);
                let (region, page) = ((at / REGION) as usize, (at % REGION / PAGE) as usize);
                let space = word(2) as u32 as usize;
                let changes = word(1) == CHANGE;
                if space >= SPACES || !changes && (region >= REGIONS || page >= REGION_PAGES || word(1) & PRESENT != 0) {
                    wrote(&ram, FAULT + 20, &1u32.to_le_bytes());
                    return;
                }
                let mut pager = pager.lock().expect("no panic");
                let script = if changes { pager.change(space) } else { pager.fault(space, region * REGION_PAGES + page) };
                drop(pager);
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
            let (ram, wrote, over) = (&g.ram, wrote.clone(), &over);
            scope.spawn(move || {
                let mut done = 0u64;
                while over.load(Ordering::Relaxed) == 0 {
                    let Ok(read) = orders.recv_timeout(Duration::from_millis(20)) else { continue };
                    for (i, piece) in read.bytes.chunks(read.piece).enumerate() {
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
        (&mut sums.moves, c.moves),
        (&mut sums.rewrites, c.rewrites),
    ] {
        *sum += n;
    }
    sums.after_retired += (0..setup.cpus).map(|cpu| g.machine.counters(cpu).after_retired).sum::<u64>();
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
        let setup = Setup {
            cpus: r.of(most),
            frames: r.of(&[48, 80, 128, 200, ENOUGH_FRAMES, ENOUGH_FRAMES]),
            code_cache: r.of(&[64 << 10, 128 << 10, 256 << 10, 8 << 20]),
        };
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
        // The least is a debug build with the interpreter alone: 33 and 17.
        assert!(sums.moves > 10 && sums.rewrites > 5, "{sums:?}");
        assert!(!engines().contains(&Engine::Translate) || evictions > 0);
    }
    if full() && engines().contains(&Engine::Translate) && seeds >= MANY_SEEDS {
        assert!(sums.after_retired > 0, "nobody wrote to a page whose blocks were retired: {sums:?}");
    }
}
