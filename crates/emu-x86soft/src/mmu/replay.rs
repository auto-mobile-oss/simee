//! What one vCPU asked of its TLB and its shortcuts in a boot, from `SIMEE_X86_RECORD_FILE`.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Read};

use super::*;

/// What a record holds. After a find come the table words that it read.
#[derive(Clone, Copy, Debug)]
enum Asked {
    Look { va: u64, pcid: u16 },
    Insert { va: u64, pcid: u16, page: Page },
    Flush(Flush),
    Find { va: u64, cr3: u64, write: bool },
    Word(u64),
}

struct Record(BufReader<File>);

impl Record {
    fn open() -> Option<Record> {
        let Some(path) = std::env::var_os("SIMEE_X86_RECORD_FILE") else {
            println!("skipped: SIMEE_X86_RECORD_FILE names no record");
            return None;
        };
        Some(Record(BufReader::with_capacity(1 << 20, File::open(path).expect("the record"))))
    }

    fn word(&mut self) -> u64 {
        let mut word = [0; 8];
        self.0.read_exact(&mut word).expect("a whole record");
        u64::from_le_bytes(word)
    }
}

fn page_of(frame: u64, bits: u64) -> Page {
    let flag = |i: u64| bits >> (18 + i) & 1 != 0;
    let size = [Size::Small, Size::Large, Size::Huge][(bits >> 16 & 3) as usize];
    Page { frame, size, writable: flag(0), user: flag(1), no_execute: flag(2), global: flag(3), dirty: flag(4) }
}

impl Iterator for Record {
    type Item = Asked;

    fn next(&mut self) -> Option<Asked> {
        let mut letter = [0];
        if self.0.read(&mut letter).expect("readable") == 0 {
            return None;
        }
        Some(match letter[0] {
            b'l' => Asked::Look { va: self.word(), pcid: self.word() as u16 },
            b'n' => {
                let (va, frame, bits) = (self.word(), self.word(), self.word());
                Asked::Insert { va, pcid: bits as u16, page: page_of(frame, bits) }
            }
            b'g' => {
                let (kind, va) = (self.word(), self.word());
                let pcid = (kind >> 8) as u16;
                Asked::Flush(match kind & 0xff {
                    0 => Flush::Nothing,
                    1 => Flush::All,
                    2 => Flush::NotGlobal,
                    3 => Flush::Pcid(pcid),
                    4 => Flush::Page { va, pcid },
                    5 => Flush::PageNotGlobal { va, pcid },
                    kind => panic!("no flush is {kind}"),
                })
            }
            b's' => Asked::Find { va: self.word(), cr3: self.word(), write: self.word() != 0 },
            b'd' => Asked::Word(self.word()),
            letter => panic!("no record begins with {letter}"),
        })
    }
}

/// The least recently used goes.
struct Lines {
    sets: usize,
    ways: usize,
    held: Vec<u64>,
    missed: u64,
}

impl Lines {
    fn new(lines: usize, ways: usize) -> Lines {
        Lines { sets: lines / ways, ways, held: vec![u64::MAX; lines], missed: 0 }
    }
    fn touch(&mut self, line: u64) {
        let set = line as usize % self.sets * self.ways;
        let set = &mut self.held[set..set + self.ways];
        let at = set.iter().position(|l| *l == line).unwrap_or_else(|| {
            self.missed += 1;
            set.len() - 1
        });
        set[..=at].rotate_right(1);
        set[0] = line;
    }
}

/// Shortcuts of another shape, by what they'd have to look up again.
struct Shape {
    name: String,
    slots: usize,
    /// Another CR3 leaves the others' alone.
    tagged: bool,
    /// A flush for one PCID leaves the others' alone.
    by_pcid: bool,
    held: Vec<(u64, u64, u64)>,
    epochs: HashMap<u64, u64>,
    all: u64,
    cr3: u64,
    descents: u64,
}

impl Shape {
    fn new(slots: usize, tagged: bool, by_pcid: bool) -> Shape {
        let name =
            format!("{slots} slots{}{}", if tagged { ", CR3 in the tag" } else { "" }, if by_pcid { ", flushed by PCID" } else { "" });
        let held = vec![(0, 0, 0); slots];
        Shape { name, slots, tagged, by_pcid, held, epochs: HashMap::new(), all: 1, cr3: 0, descents: 0 }
    }
    fn flush(&mut self, what: Flush) {
        match what {
            Flush::Nothing if self.by_pcid => {}
            Flush::Pcid(p) | Flush::Page { pcid: p, .. } | Flush::PageNotGlobal { pcid: p, .. } if self.by_pcid => {
                self.all += 1;
                self.epochs.insert(p.into(), self.all);
            }
            _ => {
                self.all += 1;
                self.epochs.clear();
                self.epochs.insert(u64::MAX, self.all);
            }
        }
    }
    fn find(&mut self, va: u64, cr3: u64, failed: bool) -> bool {
        if !self.tagged && self.cr3 != cr3 {
            self.cr3 = cr3;
            self.all += 1;
            self.epochs.clear();
            self.epochs.insert(u64::MAX, self.all);
        }
        let newest = |p: u64| self.epochs.get(&p).copied().unwrap_or(0);
        let since = newest(u64::MAX).max(newest(cr3 & 0xfff));
        let number = va >> 21;
        let slot = &mut self.held[number as usize % self.slots];
        let found = slot.0 == number && slot.1 == cr3 && slot.2 > since;
        if !found {
            self.descents += 1;
            self.all += 1;
            *slot = (number, cr3, self.all);
        }
        if failed {
            slot.2 = 0;
        }
        found
    }
}

#[test]
#[ignore = "needs a record"]
fn simd_speed_0_what_a_boot_asks() {
    let mark = std::env::temp_dir().join("simee-x86soft-counted");
    if mark.exists() {
        return;
    }
    let Some(record) = Record::open() else { return };
    let mut record = record.peekable();
    let mut counts: HashMap<&str, u64> = HashMap::new();
    let mut tlb = Tlb::new();
    let mut shapes = Vec::new();
    for slots in [64, 256, 1024] {
        for (tagged, by_pcid) in [(false, false), (true, false), (true, true)] {
            shapes.push(Shape::new(slots, tagged, by_pcid));
        }
    }
    let mut caches = [(512, 8), (16384, 8), (65536, 16)].map(|(lines, ways)| (lines, Lines::new(lines, ways), Lines::new(lines, ways)));
    let mut hosts = [(64, 4), (2048, 8)].map(|(pages, ways)| (pages, Lines::new(pages, ways)));
    let (mut words, mut lines, mut tables) = (HashSet::new(), HashSet::new(), HashSet::new());
    let (mut highest, mut pcids, mut roots) = (0, HashSet::new(), HashSet::new());
    let mut levels = [0u64; 6];
    let mut since_flush = 0u64;
    let mut runs = [0u64; 24];
    // Finds that a table's slot had an answer for, and which still read all the levels: the one before must have failed.
    let mut looked = None;
    while let Some(asked) = record.next() {
        match asked {
            Asked::Look { va, pcid } => {
                looked = Some(va);
                let found = tlb.find(va, pcid);
                *counts
                    .entry(match found.map(|p| (p.size, p.global)) {
                        None => "looks: nothing",
                        Some((Size::Small, false)) => "looks: 4 KiB",
                        Some((Size::Small, true)) => "looks: 4 KiB, global",
                        Some((Size::Large, _)) => "looks: 2 MiB",
                        Some((Size::Huge, _)) => "looks: 1 GiB",
                    })
                    .or_default() += 1;
                if found.is_some() && matches!(record.peek(), Some(Asked::Find { va: next, .. }) if *next == va) {
                    *counts.entry("looks: found, not usable").or_default() += 1;
                }
            }
            Asked::Insert { va, pcid, page } => {
                *counts
                    .entry(match page.size {
                        Size::Small => "inserts: 4 KiB",
                        Size::Large => "inserts: 2 MiB",
                        Size::Huge => "inserts: 1 GiB",
                    })
                    .or_default() += 1;
                tlb.insert(va, pcid, page);
            }
            Asked::Flush(what) => {
                let scans = |t: &Tlb, va| t.large[0] & large_bit(Size::Large, va) != 0 || t.large[1] & large_bit(Size::Huge, va) != 0;
                let kind = match what {
                    Flush::Nothing => "flushes: nothing",
                    Flush::All => "flushes: all",
                    Flush::NotGlobal => "flushes: not global",
                    Flush::Pcid(_) => "flushes: a PCID",
                    Flush::Page { .. } => "flushes: a page",
                    Flush::PageNotGlobal { .. } => "flushes: a page, not global",
                };
                *counts.entry(kind).or_default() += 1;
                if let Flush::Page { va, pcid } | Flush::PageNotGlobal { va, pcid } = what {
                    if scans(&tlb, va) {
                        *counts.entry("flushes of a page that scan").or_default() += 1;
                        let large = tlb.slots.iter().filter(|s| s.space >= 1 && s.page.size != Size::Small);
                        *counts.entry("  large pieces they see").or_default() += large.count() as u64;
                        let over = |s: &&Slot| s.page.size != Size::Small && ((s.number << 12) ^ va) & !offset_mask(s.page.size) == 0;
                        let gone = tlb.slots.iter().filter(over).count();
                        *counts.entry("  that have pieces to drop").or_default() += u64::from(gone != 0);
                    }
                    if pcid == 0 {
                        *counts.entry("flushes of a page for PCID 0").or_default() += 1;
                    }
                }
                tlb.flush(what);
                shapes.iter_mut().for_each(|s| s.flush(what));
                runs[(64 - since_flush.leading_zeros()) as usize % 24] += 1;
                since_flush = 0;
            }
            Asked::Find { va, cr3, write } => {
                since_flush += 1;
                pcids.insert(cr3 & 0xfff);
                roots.insert(cr3);
                let mut read = Vec::new();
                while let Some(Asked::Word(at)) = record.peek() {
                    read.push(*at);
                    record.next();
                }
                levels[read.len().min(5)] += 1;
                let inside = looked.take() == Some(va);
                *counts
                    .entry(match (inside, write) {
                        (true, false) => "finds of `page`",
                        (true, true) => "finds of `page`, to write",
                        (false, false) => "finds for the area",
                        (false, true) => "finds for the area, to write",
                    })
                    .or_default() += 1;
                let last = read.last().copied().unwrap_or(0);
                let whole = matches!(read.len(), 1 | 4) && last >> 3 & 511 == va >> 12 & 511;
                let next = record.peek();
                let failed = !whole
                    || inside && !matches!(next, Some(Asked::Insert { va: at, .. }) if *at == va)
                    || !inside && matches!(next, Some(Asked::Look { va: at, .. }) if *at == va);
                if failed {
                    *counts.entry(if whole { "finds that seem to fail at the end" } else { "finds that fail on the way" }).or_default() +=
                        1;
                }
                for (i, shape) in shapes.iter_mut().enumerate() {
                    let found = shape.find(va, cr3, failed);
                    if i == 0 && found != (read.len() == 1) {
                        *counts
                            .entry(if found { "finds where the model has it" } else { "finds where the model lacks it" })
                            .or_default() += 1;
                    }
                }
                for (i, at) in read.iter().enumerate() {
                    highest = highest.max(*at);
                    words.insert(*at);
                    lines.insert(at >> 6);
                    tables.insert(at >> 12);
                    for (_, all, leaves) in &mut caches {
                        all.touch(at >> 6);
                        if i + 1 == read.len() {
                            leaves.touch(at >> 6);
                        }
                    }
                    hosts.iter_mut().for_each(|(_, h)| h.touch(at >> 12));
                }
            }
            Asked::Word(_) => unreachable!("a find comes first"),
        }
    }
    let mut counts: Vec<_> = counts.into_iter().collect();
    counts.sort_unstable();
    counts.iter().for_each(|(what, n)| println!("{what}: {n}"));
    println!("finds by the words they read, 0 to 5: {levels:?}");
    println!("flushes by the finds before them, in powers of 2 (0, 1, 2-3, 4-7...): {runs:?}");
    println!("words {}, lines {}, tables {}, the highest at {highest:#x}", words.len(), lines.len(), tables.len());
    println!("PCIDs {pcids:?}, CR3s {}", roots.len());
    for (n, all, leaves) in caches {
        println!("a cache of {n} lines for those words alone misses {}, for the last level alone {}", all.missed, leaves.missed);
    }
    for (n, h) in hosts {
        println!("a TLB of {n} pages for them alone misses {}", h.missed);
    }
    shapes.iter().for_each(|s| println!("{}: {} descents", s.name, s.descents));
    let _ = std::fs::write(mark, "");
}
