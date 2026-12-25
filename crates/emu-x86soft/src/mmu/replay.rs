//! What one vCPU asked of its TLB and its shortcuts in a boot, from `SIMEE_X86_RECORD_FILE`.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::hint::black_box;
use std::io::{BufReader, Read};
use std::sync::Arc;
use std::time::{Duration, Instant};

use emu_hvf::GuestRam;
use emu_x86walk::{PAGE_SIZE, PRESENT, USER, WRITABLE};

use super::*;

/// What a record holds. After a find come the table words that it read.
#[derive(Clone, Copy, Debug)]
enum Asked {
    Look { va: u64, pcid: u16 },
    Insert { va: u64, page: Page },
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
                Asked::Insert { va, page: page_of(frame, bits) }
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

/// The questions of a boot as a vCPU's `Bus` gets them, and what the guest wrote to its tables in between, as far as the answers show it.
#[derive(Clone, Copy)]
enum Event {
    /// [`Bus::page`]. `missed`: the TLB of then had no answer.
    Page {
        va: u64,
        cr3: u64,
        write: bool,
        missed: bool,
    },
    /// [`Bus::page_for_area`].
    Area {
        va: u64,
        cr3: u64,
        write: bool,
    },
    /// What went into the TLB of then.
    Insert {
        va: u64,
        pcid: u16,
        page: Page,
    },
    Flush(Flush),
    Store {
        at: u64,
        value: u64,
    },
}

/// A find with the table words that it read.
#[derive(Clone, Copy)]
enum Item {
    Look(u64, u16),
    Insert(u64, Page),
    Flush(Flush),
    Find { va: u64, cr3: u64, write: bool, read: [u64; 4], levels: usize },
}

const GOOD: u64 = PRESENT | WRITABLE | USER | ACCESSED | DIRTY;

struct Boot {
    record: std::iter::Peekable<Record>,
    ahead: VecDeque<Item>,
    tlb: Tlb,
    /// Each table word: what is in it, and the last window that used it.
    words: HashMap<u64, (u64, u32)>,
    window: u32,
    roots: HashMap<u16, u64>,
    /// Stores that may be made before the window, since nothing in it used the word before.
    before: Vec<(u64, u64)>,
    events: Vec<Event>,
}

impl Boot {
    fn open() -> Option<Boot> {
        Some(Boot {
            record: Record::open()?.peekable(),
            ahead: VecDeque::new(),
            tlb: Tlb::new(),
            words: HashMap::new(),
            window: 0,
            roots: HashMap::new(),
            before: Vec::new(),
            events: Vec::new(),
        })
    }

    fn peek(&mut self, n: usize) -> Option<Item> {
        while self.ahead.len() <= n {
            let item = match self.record.next()? {
                Asked::Look { va, pcid } => Item::Look(va, pcid),
                Asked::Insert { va, page } => Item::Insert(va, page),
                Asked::Flush(what) => Item::Flush(what),
                Asked::Word(_) => unreachable!("a find comes first"),
                Asked::Find { va, cr3, write } => {
                    let (mut read, mut levels) = ([0; 4], 0);
                    while let Some(Asked::Word(at)) = self.record.peek() {
                        read[levels] = *at;
                        levels += 1;
                        self.record.next();
                    }
                    Item::Find { va, cr3, write, read, levels }
                }
            };
            self.ahead.push_back(item);
        }
        self.ahead.get(n).copied()
    }

    fn set(&mut self, at: u64, value: u64) {
        let (old, used) = self.words.insert(at, (value, self.window)).unwrap_or((0, u32::MAX));
        if old != value {
            if used == self.window { self.events.push(Event::Store { at, value }) } else { self.before.push((at, value)) }
        }
    }

    /// Has the tables lead to `page`, or nowhere. `late`: the walk is to set the accessed bit itself.
    fn lead(&mut self, read: &[u64], page: Option<Option<Page>>, write: bool, late: bool) {
        for (i, at) in read.iter().enumerate() {
            let Some(next) = read.get(i + 1) else { break };
            self.set(*at, next & !0xfff | PRESENT | WRITABLE | USER | ACCESSED);
        }
        let Some(&at) = read.last() else { return };
        match page {
            Some(Some(page)) => {
                let size = if page.size == Size::Small { 0 } else { PAGE_SIZE };
                let value = leaf::Leaf::new(page).0 | PRESENT | ACCESSED | size;
                if late {
                    self.set(at, value & !ACCESSED);
                    self.words.insert(at, (value, self.window));
                } else {
                    self.set(at, value);
                }
            }
            Some(None) => self.set(at, 0),
            // Some page that lets it: which one the record doesn't say, if it hasn't before.
            None => {
                let now = self.words.get(&at).map_or(0, |w| w.0);
                let page = if now & PRESENT != 0 { now } else { (at << 9 & 0x7fff_f000) | GOOD };
                self.set(at, page | ACCESSED | if write { WRITABLE | DIRTY } else { 0 });
            }
        }
    }

    /// The next `n` events or so. False at the end.
    fn fill(&mut self, n: usize) -> bool {
        self.window += 1;
        self.events.clear();
        self.before.clear();
        while self.events.len() < n {
            let Some(item) = self.peek(0) else { return !self.events.is_empty() };
            self.ahead.pop_front();
            match item {
                Item::Flush(what) => {
                    self.tlb.flush(what);
                    self.events.push(Event::Flush(what));
                }
                Item::Insert(..) => unreachable!("a find comes first"),
                Item::Look(va, pcid) => self.look(va, pcid, None),
                Item::Find { va, cr3, write, read, levels } => {
                    self.roots.insert(cr3 as u16 & 0xfff, cr3);
                    let event = Event::Area { va, cr3, write };
                    let asks_page = matches!(self.peek(0), Some(Item::Look(at, _)) if at == va);
                    let again = matches!(self.peek(1), Some(Item::Find { va: at, levels: 4, .. }) if at == va);
                    if asks_page && (matches!(levels, 2 | 3) || again) {
                        let Some(Item::Look(_, pcid)) = self.ahead.pop_front() else { unreachable!() };
                        self.look(va, pcid, Some((event, read, levels)));
                    } else {
                        self.lead(&read[..levels], None, write, false);
                        self.events.push(event);
                    }
                }
            }
        }
        true
    }

    /// `Bus::page`, which may be the end of `Bus::page_for_area`.
    fn look(&mut self, va: u64, pcid: u16, area: Option<(Event, [u64; 4], usize)>) {
        let Some(Item::Find { va: _, cr3, write, read, levels }) =
            self.peek(0).filter(|i| matches!(i, Item::Find { va: at, .. } if *at == va))
        else {
            let page = self.tlb.find(va, pcid);
            if let Some((event, read, levels)) = area {
                self.lead(&read[..levels], Some(page), false, false);
                self.events.push(event);
            } else {
                let cr3 = self.roots.get(&pcid).copied().unwrap_or(pcid.into());
                self.events.push(Event::Page { va, cr3, write: false, missed: false });
            }
            return;
        };
        self.ahead.pop_front();
        self.roots.insert(cr3 as u16 & 0xfff, cr3);
        let page = match self.peek(0) {
            Some(Item::Insert(at, page)) if at == va => {
                self.ahead.pop_front();
                Some(page)
            }
            _ => None,
        };
        self.lead(&read[..levels], Some(page), write, area.is_some() && levels == 4);
        self.events.push(area.map_or(Event::Page { va, cr3, write, missed: true }, |a| a.0));
        if let Some(page) = page {
            self.tlb.insert(va, pcid, page);
            self.events.push(Event::Insert { va, pcid, page });
        }
    }
}

/// What a vCPU does between two questions, for a table that is asked: other memory goes through the caches.
struct Others(Vec<u64>, usize);

impl Others {
    /// 64 lines of 2 MiB.
    fn work(&mut self) {
        let from = self.1;
        self.1 = (from + 512) % self.0.len();
        self.0[from..from + 512].iter_mut().step_by(8).for_each(|w| *w = w.wrapping_add(1));
    }
}

trait Pages {
    fn find(&mut self, va: u64, pcid: u16) -> Option<Page>;
    fn insert(&mut self, va: u64, pcid: u16, page: Page);
    fn flush(&mut self, what: Flush);
    fn leaf(&mut self, _va: u64, _pcid: u16) -> Option<(leaf::Leaf, Size)> {
        unreachable!("only the new one has leaves")
    }
}

macro_rules! pages {
    ($what:ty, $find:ident) => {
        impl Pages for $what {
            #[inline]
            fn find(&mut self, va: u64, pcid: u16) -> Option<Page> {
                <$what>::$find(self, va, pcid)
            }
            #[inline]
            fn insert(&mut self, va: u64, pcid: u16, page: Page) {
                <$what>::insert(self, va, pcid, page);
            }
            #[inline]
            fn flush(&mut self, what: Flush) {
                <$what>::flush(self, what);
            }
        }
    };
}
pages!(Tlb, find);

impl<const S: usize, const L: usize> Pages for tlb::Tlb<S, L> {
    #[inline]
    fn find(&mut self, va: u64, pcid: u16) -> Option<Page> {
        tlb::Tlb::find(self, va, pcid)
    }
    #[inline]
    fn insert(&mut self, va: u64, pcid: u16, page: Page) {
        tlb::Tlb::insert(self, va, pcid, page);
    }
    #[inline]
    fn flush(&mut self, what: Flush) {
        tlb::Tlb::flush(self, what);
    }
    #[inline]
    fn leaf(&mut self, va: u64, pcid: u16) -> Option<(leaf::Leaf, Size)> {
        tlb::Tlb::leaf(self, va, pcid)
    }
}

struct NoPages;

impl Pages for NoPages {
    fn find(&mut self, va: u64, _: u16) -> Option<Page> {
        black_box(va);
        None
    }
    fn insert(&mut self, _: u64, _: u16, _: Page) {}
    fn flush(&mut self, what: Flush) {
        black_box(what);
    }
}

/// How `drop_page` finds the pieces of larger pages, where all else is as it was.
#[derive(Clone, Copy, PartialEq)]
enum Way {
    /// In half of the slots: a 2 MiB page's pieces are nowhere else.
    Half,
    /// A count for each of 4096 hashes of a page's number in place of a bit for each of 64.
    Counts,
    /// A word for each slot, compared one by one.
    Words,
    /// Without a branch, which the compiler makes SSE2 of.
    Lanes,
}

struct Scan<const WAY: usize> {
    tlb: Tlb,
    counts: Box<[u16; 4096]>,
    /// The first address of a larger page, with 1 for 1 GiB in bit 20 and whose it is below.
    larger: Box<[u64; SLOTS]>,
}

impl<const WAY: usize> Scan<WAY> {
    const WAY: Way = [Way::Half, Way::Counts, Way::Words, Way::Lanes][WAY];

    fn new() -> Self {
        Scan { tlb: Tlb::new(), counts: Box::new([0; 4096]), larger: Box::new([0; SLOTS]) }
    }
    fn count(size: Size, va: u64) -> usize {
        let number = va >> offset_mask(size).count_ones();
        ((number ^ number >> 11 ^ u64::from(size == Size::Huge) << 11) & 4095) as usize
    }
    fn find(&mut self, va: u64, pcid: u16) -> Option<Page> {
        self.tlb.find(va, pcid)
    }
    fn insert(&mut self, va: u64, pcid: u16, page: Page) {
        let at = (va >> 12) as usize % SLOTS;
        let was = self.tlb.slots[at];
        self.tlb.insert(va, pcid, page);
        match Self::WAY {
            Way::Half => {}
            Way::Counts => {
                if was.space != 0 && was.page.size != Size::Small {
                    self.counts[Self::count(was.page.size, was.number << 12)] -= 1;
                }
                if page.size != Size::Small {
                    self.counts[Self::count(page.size, va)] += 1;
                }
            }
            Way::Words | Way::Lanes => {
                let huge = u64::from(page.size == Size::Huge) << 20;
                let space = self.tlb.slots[at].space;
                assert!(space < 1 << 20);
                self.larger[at] = if page.size == Size::Small { 0 } else { va & !offset_mask(page.size) | huge | space };
            }
        }
    }
    fn flush(&mut self, what: Flush) {
        let (va, pcid, global_too) = match what {
            Flush::Page { va, pcid } => (va, pcid, true),
            Flush::PageNotGlobal { va, pcid } => (va, pcid, false),
            _ => return self.tlb.flush(what),
        };
        let (space, global) = (self.tlb.space(pcid), self.tlb.global);
        let whose = |s: &Slot| s.space == space || global_too && s.space == global;
        let first = (va >> 12) as usize % SLOTS;
        let slot = &mut self.tlb.slots[first];
        if slot.number == va >> 12 && slot.page.size == Size::Small && whose(slot) {
            *slot = EMPTY;
        }
        let over = |s: &Slot| s.space != 0 && s.page.size != Size::Small && ((s.number << 12) ^ va) & !offset_mask(s.page.size) == 0;
        match Self::WAY {
            Way::Half => {
                let from = (va >> 21) as usize % 2 * 512;
                self.tlb.slots[from..from + 512].iter_mut().filter(|s| over(s) && whose(s)).for_each(|s| *s = EMPTY);
            }
            Way::Counts => {
                if self.counts[Self::count(Size::Large, va)] == 0 && self.counts[Self::count(Size::Huge, va)] == 0 {
                    return;
                }
                for slot in self.tlb.slots.iter_mut().filter(|s| over(s) && whose(s)) {
                    self.counts[Self::count(slot.page.size, slot.number << 12)] -= 1;
                    *slot = EMPTY;
                }
            }
            Way::Words | Way::Lanes => {
                let global = if global_too { global } else { space };
                let (large, huge) = (va & !offset_mask(Size::Large), va & !offset_mask(Size::Huge) | 1 << 20);
                let wanted = [large | space, large | global, huge | space, huge | global];
                for (words, slots) in self.larger.as_chunks_mut::<8>().0.iter_mut().zip(self.tlb.slots.as_chunks_mut::<8>().0) {
                    let any = if Self::WAY == Way::Lanes { any_of(words, wanted) } else { first_of(words, wanted) };
                    if any {
                        for (word, slot) in words.iter_mut().zip(slots).filter(|(w, _)| wanted.contains(w)) {
                            (*word, *slot) = (0, EMPTY);
                        }
                    }
                }
            }
        }
    }
}
pages!(Scan<0>, find);
pages!(Scan<1>, find);
pages!(Scan<2>, find);
pages!(Scan<3>, find);

fn any_of(words: &[u64], wanted: [u64; 4]) -> bool {
    words.iter().fold(false, |any, w| any | (*w == wanted[0]) | (*w == wanted[1]) | (*w == wanted[2]) | (*w == wanted[3]))
}

fn first_of(words: &[u64], wanted: [u64; 4]) -> bool {
    words.iter().any(|w| wanted.contains(w))
}

trait Finds<'a> {
    fn find(&mut self, memory: &'a Memory, paging: &Paging, va: u64, access: Access) -> Option<Page>;
    fn forget(&mut self);
}

impl<'a> Finds<'a> for Shortcuts<'a> {
    fn find(&mut self, memory: &'a Memory, paging: &Paging, va: u64, access: Access) -> Option<Page> {
        Shortcuts::find(self, memory, paging, va, access)
    }
    fn forget(&mut self) {
        Shortcuts::forget(self);
    }
}

impl<'a, const N: usize, const LARGE: bool, const D: usize> Finds<'a> for shortcuts::Shortcuts<'a, N, LARGE, D> {
    fn find(&mut self, memory: &'a Memory, paging: &Paging, va: u64, access: Access) -> Option<Page> {
        shortcuts::Shortcuts::find(self, memory, paging, va, access)
    }
    fn forget(&mut self) {
        shortcuts::Shortcuts::forget(self);
    }
}

struct NoFinds;

impl Finds<'_> for NoFinds {
    fn find(&mut self, _: &Memory, _: &Paging, va: u64, _: Access) -> Option<Page> {
        black_box(va);
        None
    }
    fn forget(&mut self) {}
}

/// `Bus::page` and `Bus::page_for_area` with these tables. `PAGE` is how `page` goes about it: as it was, with what comes after a miss out
/// of the way, and with one comparison for the rights besides.
struct Desk<'a, T, S, const PAGE: u8> {
    misses: u64,
    tlb: T,
    shortcuts: S,
    memory: &'a Memory,
    cpu: Cpu,
}

impl<'a, T: Pages, S: Finds<'a>, const PAGE: u8> Desk<'a, T, S, PAGE> {
    fn paging(&self, s: &CpuState) -> Paging {
        Paging::new(self.cpu, s.cr0, s.cr3, s.cr4, s.msr.efer, s.rflags)
    }

    #[inline(never)]
    fn page(&mut self, s: &CpuState, va: u64, access: Access) -> Option<Page> {
        if s.cr0 & cr0::PG == 0 {
            return None;
        }
        let paging = self.paging(s);
        let pcid = current_pcid(s.cr3, s.cr4);
        if PAGE == 2 {
            if let Some((leaf, size)) = self.tlb.leaf(va, pcid)
                && leaf::Needs::of_a_page(&paging, access).met(leaf)
            {
                return Some(leaf.page(size));
            }
        } else if let Some(page) = self.tlb.find(va, pcid)
            && usable(&paging, page, access)
        {
            return Some(page);
        }
        if PAGE == 0 { self.missed(&paging, pcid, va, access) } else { self.miss(s, va, access) }
    }

    #[inline(never)]
    fn miss(&mut self, s: &CpuState, va: u64, access: Access) -> Option<Page> {
        self.missed(&self.paging(s), current_pcid(s.cr3, s.cr4), va, access)
    }

    #[inline]
    fn missed(&mut self, paging: &Paging, pcid: u16, va: u64, access: Access) -> Option<Page> {
        self.misses += 1;
        let page = self.shortcuts.find(self.memory, paging, va, access).or_else(|| match walk(&mut &*self.memory, paging, va, access) {
            Outcome::Mapped(page) => Some(page),
            _ => None,
        })?;
        self.tlb.insert(va, pcid, page);
        Some(page)
    }

    #[inline(never)]
    fn page_for_area(&mut self, s: &CpuState, va: u64, access: Access) -> Option<Page> {
        if s.cr0 & cr0::PG != 0
            && let Some(page) = self.shortcuts.find(self.memory, &self.paging(s), va, access)
        {
            return Some(page);
        }
        self.page(s, va, access)
    }
}

type Cut<'a, const N: usize, const LARGE: bool, const D: usize> = shortcuts::Shortcuts<'a, N, LARGE, D>;

/// Which of a window's events an arm gets.
#[derive(Clone, Copy, PartialEq)]
enum Part {
    /// `page`, `page_for_area` and the flushes: all of the bus's work.
    All,
    /// The shortcuts alone.
    Finds,
    /// The TLB alone, with a clock around each flush of a page.
    Tlb,
}

type Run<'a> = Box<dyn FnMut(&[Event], &mut Vec<u64>, Option<&mut Others>) -> Duration + 'a>;

struct Arm<'a> {
    name: &'static str,
    part: Part,
    run: Run<'a>,
    memory: &'a Memory,
    /// Hot, and with others' work in between.
    took: [Duration; 2],
    flushes: std::rc::Rc<std::cell::Cell<Duration>>,
    misses: std::rc::Rc<std::cell::Cell<u64>>,
    log: Vec<u64>,
    hits: u64,
    other: u64,
    none: u64,
}

fn arm<'a, T: Pages + 'a, S: Finds<'a> + 'a>(name: &'static str, part: Part, tlb: T, shortcuts: S, memory: &'a Memory) -> Arm<'a> {
    arm_of::<T, S, 0>(name, part, tlb, shortcuts, memory)
}

fn arm_of<'a, T: Pages + 'a, S: Finds<'a> + 'a, const PAGE: u8>(
    name: &'static str,
    part: Part,
    tlb: T,
    shortcuts: S,
    memory: &'a Memory,
) -> Arm<'a> {
    let flushes = std::rc::Rc::new(std::cell::Cell::new(Duration::ZERO));
    let clock = flushes.clone();
    let misses = std::rc::Rc::new(std::cell::Cell::new(0));
    let missed = misses.clone();
    let mut bus = Desk::<T, S, PAGE> { misses: 0, tlb, shortcuts, memory, cpu: Cpu { physical_bits: 40, huge_pages: true } };
    let mut s = super::tests::kernel();
    s.cr4 |= emu_x86cpu::cr4::PCIDE;
    if name == "nothing" {
        s.cr0 &= !cr0::PG;
    }
    let run = move |events: &[Event], log: &mut Vec<u64>, mut others: Option<&mut Others>| {
        let mut flushes = Duration::ZERO;
        // Not for the compiler to know.
        let by = black_box(By::Supervisor);
        let begin = Instant::now();
        for event in events {
            let access = |write| Access { kind: if write { Operation::Write } else { Operation::Read }, by };
            let (va, page) = match *event {
                Event::Page { va, cr3, write, missed } => {
                    if part == Part::Finds && !missed {
                        continue;
                    }
                    if let Some(others) = &mut others {
                        others.work();
                    }
                    s.cr3 = cr3;
                    let page = match part {
                        Part::All => bus.page(&s, va, access(write)),
                        Part::Finds => bus.shortcuts.find(memory, &bus.paging(&s), va, access(write)),
                        Part::Tlb => bus.tlb.find(va, cr3 as u16 & 0xfff),
                    };
                    (va, page)
                }
                Event::Area { va, cr3, write } => {
                    if part == Part::Tlb {
                        continue;
                    }
                    if let Some(others) = &mut others {
                        others.work();
                    }
                    s.cr3 = cr3;
                    let page = match part {
                        Part::All => bus.page_for_area(&s, va, access(write)),
                        _ => bus.shortcuts.find(memory, &bus.paging(&s), va, access(write)),
                    };
                    (va, page)
                }
                Event::Insert { va, pcid, page } => {
                    if part == Part::Tlb {
                        bus.tlb.insert(va, pcid, page);
                    }
                    continue;
                }
                Event::Flush(what) => {
                    match part {
                        Part::Tlb if matches!(what, Flush::Page { .. }) => {
                            let begin = Instant::now();
                            bus.tlb.flush(what);
                            flushes += begin.elapsed();
                        }
                        Part::Tlb => bus.tlb.flush(what),
                        Part::Finds => bus.shortcuts.forget(),
                        Part::All => {
                            bus.tlb.flush(what);
                            bus.shortcuts.forget();
                        }
                    }
                    continue;
                }
                Event::Store { at, value } => {
                    if part != Part::Tlb
                        && let Some(words) = memory.words(at)
                    {
                        words[at as usize / 8 % 512].store(value, Ordering::Release);
                    }
                    continue;
                }
            };
            log.push(page.map_or(0, |page| physical(page, va) | 1));
        }
        clock.set(clock.get() + flushes);
        missed.set(bus.misses);
        begin.elapsed() - flushes
    };
    Arm { name, part, run: Box::new(run), memory, took: [Duration::ZERO; 2], flushes, misses, log: Vec::new(), hits: 0, other: 0, none: 0 }
}

#[test]
#[ignore = "needs a record"]
fn simd_speed_of_a_boots_questions() {
    const WINDOW: usize = 1 << 18;
    let Some(mut boot) = Boot::open() else { return };
    let memories: Vec<Memory> = (0..20).map(|_| Memory::new(Arc::new(GuestRam::sparse(0, 2 << 30).expect("RAM")))).collect();
    let mut left = memories.iter();
    let mut memory = || left.next().expect("enough of them");
    let small = memory();
    let huge = Arc::new(GuestRam::sparse(0, 2 << 30).expect("RAM"));
    println!("huge pages: {:?}", huge.advise(emu_hvf::RamAdvice { hugepage: true, mergeable: false }));
    let huge = Memory::new(huge);
    let mut arms = vec![
        arm("nothing", Part::All, NoPages, NoFinds, memory()),
        arm("as it is", Part::All, Tlb::new(), Shortcuts::new(), memory()),
        arm("both new", Part::All, <tlb::Tlb>::new(), Cut::<256, true, 0>::new(), memory()),
        arm("both new, 16 directories", Part::All, <tlb::Tlb>::new(), Cut::<256, true, 16>::new(), memory()),
        arm("both new, 64 pieces", Part::All, <tlb::Tlb>::new(), Cut::<64, true, 0>::new(), memory()),
        arm("both new, no large pieces", Part::All, <tlb::Tlb>::new(), Cut::<64, false, 0>::new(), memory()),
        arm_of::<_, _, 1>("both new, misses apart", Part::All, <tlb::Tlb>::new(), Cut::<256, true, 0>::new(), memory()),
        arm_of::<_, _, 2>("and one comparison", Part::All, <tlb::Tlb>::new(), Cut::<256, true, 0>::new(), memory()),
        arm_of::<_, _, 2>("and 256 large pages", Part::All, tlb::Tlb::<1024, 256>::new(), Cut::<256, true, 0>::new(), memory()),
        arm_of::<_, _, 2>("and 512 small ones", Part::All, tlb::Tlb::<512, 64>::new(), Cut::<256, true, 0>::new(), memory()),
        arm_of::<_, _, 2>("and 4096 small ones", Part::All, tlb::Tlb::<4096, 64>::new(), Cut::<256, true, 0>::new(), memory()),
        arm("nothing", Part::Finds, NoPages, NoFinds, memory()),
        arm("as it is", Part::Finds, NoPages, Shortcuts::new(), memory()),
        arm("one comparison, 64 tables", Part::Finds, NoPages, Cut::<64, false, 0>::new(), memory()),
        arm("large pages too, 64 pieces", Part::Finds, NoPages, Cut::<64, true, 0>::new(), memory()),
        arm("large pages too, 256 pieces", Part::Finds, NoPages, Cut::<256, true, 0>::new(), memory()),
        arm("the same on the host's huge pages", Part::Finds, NoPages, Cut::<256, true, 0>::new(), &huge),
        arm("nothing", Part::Tlb, NoPages, NoFinds, small),
        arm("as it is", Part::Tlb, Tlb::new(), NoFinds, small),
        arm("half of the slots", Part::Tlb, Scan::<0>::new(), NoFinds, small),
        arm("4096 counts", Part::Tlb, Scan::<1>::new(), NoFinds, small),
        arm("words", Part::Tlb, Scan::<2>::new(), NoFinds, small),
        arm("words, without branches", Part::Tlb, Scan::<3>::new(), NoFinds, small),
        arm("a table for each size", Part::Tlb, <tlb::Tlb>::new(), NoFinds, small),
    ];
    let mut others = Others(vec![1; 1 << 18], 0);
    // What the parts are asked, hot and with others' work, and how many flushes of a page.
    let mut asked = [[0u64; 2]; 3];
    let (mut flushes, mut stores, mut window) = (0u64, 0u64, 0);
    while boot.fill(WINDOW) {
        window += 1;
        let cold = window % 8 == 0;
        stores += (boot.before.len() + boot.events.iter().filter(|e| matches!(e, Event::Store { .. })).count()) as u64;
        flushes += boot.events.iter().filter(|e| matches!(e, Event::Flush(Flush::Page { .. }))).count() as u64;
        let n = arms.len();
        for i in 0..n {
            let arm = &mut arms[(i + window) % n];
            if arm.part != Part::Tlb {
                for (at, value) in &boot.before {
                    arm.memory.words(*at).expect("RAM")[*at as usize / 8 % 512].store(*value, Ordering::Release);
                }
            }
            arm.log.clear();
            arm.took[usize::from(cold)] += (arm.run)(&boot.events, &mut arm.log, cold.then_some(&mut others));
            arm.hits += arm.log.iter().filter(|a| **a != 0).count() as u64;
        }
        for (n, part) in [Part::All, Part::Finds, Part::Tlb].into_iter().enumerate() {
            let mut of_part = arms.iter_mut().filter(|a| a.part == part).skip(1);
            let old = of_part.next().expect("as it is");
            asked[n][usize::from(cold)] += old.log.len() as u64;
            for arm in of_part {
                assert_eq!(arm.log.len(), old.log.len());
                for (new, old) in arm.log.iter().zip(&old.log) {
                    arm.none += u64::from((*new == 0) != (*old == 0));
                    arm.other += u64::from(*new != 0 && *old != 0 && new != old);
                }
            }
        }
    }
    println!("{flushes} flushes of a page, {stores} stores to tables");
    for (n, part) in [Part::All, Part::Finds, Part::Tlb].into_iter().enumerate() {
        let [hot, cold] = asked[n];
        println!("{} questions of {}", hot + cold, ["page, page_for_area and flush", "the shortcuts", "the TLB"][n]);
        let nothing = arms.iter().find(|a| a.part == part).expect("one").took;
        let clock = arms.iter().rfind(|a| a.part == part && a.name == "nothing").expect("one").flushes.get();
        for arm in arms.iter().filter(|a| a.part == part) {
            let ns = |i: usize, n: u64| (arm.took[i].as_secs_f64() - nothing[i].as_secs_f64()) * 1e9 / n as f64;
            let boot = ns(0, hot) * (hot + cold) as f64 / 1e9;
            print!("{:44} {:6.2} ns hot, {:6.2} ns cold, {boot:.3} s a boot", arm.name, ns(0, hot), ns(1, cold));
            if part == Part::Tlb {
                let flush = (arm.flushes.get().as_secs_f64() - clock.as_secs_f64()) / flushes as f64 * 1e9;
                print!(", a flush {flush:.1} ns, {:.3} s a boot", flush * flushes as f64 / 1e9);
            }
            println!("; answers {}, others {}, only one of the two {}, TLB misses {}", arm.hits, arm.other, arm.none, arm.misses.get());
        }
    }
}
