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
    /// The page, if it is there and the access may use it.
    fn usable(&mut self, va: u64, pcid: u16, paging: &Paging, access: Access) -> Option<Page>;
    fn insert(&mut self, va: u64, pcid: u16, page: Page);
    fn flush(&mut self, what: Flush);
}

impl Pages for Tlb {
    #[inline(always)]
    fn usable(&mut self, va: u64, pcid: u16, paging: &Paging, access: Access) -> Option<Page> {
        self.find(va, pcid).filter(|page| usable(paging, *page, access))
    }
    #[inline]
    fn insert(&mut self, va: u64, pcid: u16, page: Page) {
        Tlb::insert(self, va, pcid, page);
    }
    #[inline]
    fn flush(&mut self, what: Flush) {
        Tlb::flush(self, what);
    }
}

/// The access's rights by the walk's own function.
struct Plain(tlb::Tlb);

impl Pages for Plain {
    #[inline(always)]
    fn usable(&mut self, va: u64, pcid: u16, paging: &Paging, access: Access) -> Option<Page> {
        if let Some(page) = self.0.find(va, pcid)
            && usable(paging, page, access)
        {
            return Some(page);
        }
        None
    }
    #[inline]
    fn insert(&mut self, va: u64, pcid: u16, page: Page) {
        self.0.insert(va, pcid, page);
    }
    #[inline]
    fn flush(&mut self, what: Flush) {
        self.0.flush(what);
    }
}

impl<const S: usize> Pages for tlb::Tlb<S> {
    #[inline(always)]
    fn usable(&mut self, va: u64, pcid: u16, paging: &Paging, access: Access) -> Option<Page> {
        tlb::Tlb::<S>::usable(self, va, pcid, paging, access)
    }
    #[inline]
    fn insert(&mut self, va: u64, pcid: u16, page: Page) {
        tlb::Tlb::<S>::insert(self, va, pcid, page);
    }
    #[inline]
    fn flush(&mut self, what: Flush) {
        tlb::Tlb::<S>::flush(self, what);
    }
}

struct NoPages;

impl Pages for NoPages {
    fn usable(&mut self, va: u64, _: u16, _: &Paging, _: Access) -> Option<Page> {
        black_box(va);
        None
    }
    fn insert(&mut self, _: u64, _: u16, _: Page) {}
    fn flush(&mut self, what: Flush) {
        black_box(what);
    }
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

impl<'a> Finds<'a> for shortcuts::Shortcuts<'a> {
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

/// `Bus::page` and `Bus::page_for_area` with these tables. `APART`: what comes after a miss is a function of its own.
struct Desk<'a, T, S, const APART: bool> {
    tlb: T,
    shortcuts: S,
    memory: &'a Memory,
    cpu: Cpu,
}

impl<'a, T: Pages, S: Finds<'a>, const APART: bool> Desk<'a, T, S, APART> {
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
        if let Some(page) = self.tlb.usable(va, pcid, &paging, access) {
            return Some(page);
        }
        if APART { self.miss(s, va, access) } else { self.missed(&paging, pcid, va, access) }
    }

    #[inline(never)]
    fn miss(&mut self, s: &CpuState, va: u64, access: Access) -> Option<Page> {
        self.missed(&self.paging(s), current_pcid(s.cr3, s.cr4), va, access)
    }

    #[inline]
    fn missed(&mut self, paging: &Paging, pcid: u16, va: u64, access: Access) -> Option<Page> {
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

/// Which of a window's events an arm gets.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Part {
    /// `page`, `page_for_area` and the flushes: all of the bus's work.
    All,
    /// The shortcuts alone.
    Finds,
    /// The flushes alone, of a TLB that is filled as it was then.
    Flushes,
}

type Run<'a> = Box<dyn FnMut(&[Event], &mut Vec<u64>, Option<&mut Others>) -> Duration + 'a>;

struct Arm<'a> {
    name: &'static str,
    part: Part,
    run: Run<'a>,
    memory: &'a Memory,
    /// Hot, and with others' work in between.
    took: [Duration; 2],
    log: Vec<u64>,
    other: u64,
}

fn arm<'a, T: Pages + 'a, S: Finds<'a> + 'a, const APART: bool>(
    name: &'static str,
    part: Part,
    tlb: T,
    shortcuts: S,
    memory: &'a Memory,
) -> Arm<'a> {
    let mut bus = Desk::<T, S, APART> { tlb, shortcuts, memory, cpu: Cpu { physical_bits: 40, huge_pages: true } };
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
            let (va, cr3, write, area) = match *event {
                Event::Page { va, cr3, write, missed } if part == Part::All || part == Part::Finds && missed => (va, cr3, write, false),
                Event::Area { va, cr3, write } if part != Part::Flushes => (va, cr3, write, true),
                Event::Page { .. } | Event::Area { .. } => continue,
                Event::Insert { va, pcid, page } => {
                    if part == Part::Flushes {
                        bus.tlb.insert(va, pcid, page);
                    }
                    continue;
                }
                Event::Flush(what) => {
                    match part {
                        Part::Flushes if matches!(what, Flush::Page { .. }) => {
                            let begin = Instant::now();
                            bus.tlb.flush(what);
                            flushes += begin.elapsed();
                        }
                        Part::Flushes => bus.tlb.flush(what),
                        Part::Finds => bus.shortcuts.forget(),
                        Part::All => {
                            bus.tlb.flush(what);
                            bus.shortcuts.forget();
                        }
                    }
                    continue;
                }
                Event::Store { at, value } => {
                    if part != Part::Flushes {
                        memory.words(at).expect("RAM")[at as usize / 8 % 512].store(value, Ordering::Release);
                    }
                    continue;
                }
            };
            if let Some(others) = &mut others {
                others.work();
            }
            s.cr3 = cr3;
            let page = match part {
                Part::Finds => bus.shortcuts.find(memory, &bus.paging(&s), va, access(write)),
                _ if area => bus.page_for_area(&s, va, access(write)),
                _ => bus.page(&s, va, access(write)),
            };
            log.push(page.map_or(0, |page| physical(page, va) | 1));
        }
        if part == Part::Flushes { flushes } else { begin.elapsed() }
    };
    Arm { name, part, run: Box::new(run), memory, took: [Duration::ZERO; 2], log: Vec::new(), other: 0 }
}

#[test]
#[ignore = "needs a record"]
fn simd_speed_of_a_boots_questions() {
    const WINDOW: usize = 1 << 18;
    let Some(mut boot) = Boot::open() else { return };
    let memories: Vec<Memory> = (0..11).map(|_| Memory::new(Arc::new(GuestRam::sparse(0, 2 << 30).expect("RAM")))).collect();
    let m = |i: usize| &memories[i];
    let mut arms = vec![
        arm::<_, _, false>("nothing", Part::All, NoPages, NoFinds, m(0)),
        arm::<_, _, false>("as it was", Part::All, Tlb::new(), Shortcuts::new(), m(1)),
        arm::<_, _, true>("as it is", Part::All, <tlb::Tlb>::new(), shortcuts::Shortcuts::new(), m(2)),
        arm::<_, _, true>("nothing", Part::All, NoPages, NoFinds, m(0)),
        arm::<_, _, false>("as it is, misses in line", Part::All, <tlb::Tlb>::new(), shortcuts::Shortcuts::new(), m(9)),
        arm::<_, _, true>("the rights as the walk has them", Part::All, Plain(<tlb::Tlb>::new()), shortcuts::Shortcuts::new(), m(10)),
        arm::<_, _, false>("nothing", Part::Finds, NoPages, NoFinds, m(3)),
        arm::<_, _, false>("as it was", Part::Finds, NoPages, Shortcuts::new(), m(4)),
        arm::<_, _, false>("as it is", Part::Finds, NoPages, shortcuts::Shortcuts::new(), m(5)),
        arm::<_, _, false>("nothing", Part::Flushes, NoPages, NoFinds, m(6)),
        arm::<_, _, false>("as it was", Part::Flushes, Tlb::new(), NoFinds, m(7)),
        arm::<_, _, false>("as it is", Part::Flushes, <tlb::Tlb>::new(), NoFinds, m(8)),
    ];
    let mut others = Others(vec![1; 1 << 18], 0);
    // What each part is asked, hot and with others' work.
    let mut asked = [[0u64; 2]; 4];
    let mut window = 0;
    while boot.fill(WINDOW) {
        window += 1;
        let cold = window % 8 == 0;
        for i in 0..arms.len() {
            let i = (i + window) % arms.len();
            let arm = &mut arms[i];
            for (at, value) in &boot.before {
                arm.memory.words(*at).expect("RAM")[*at as usize / 8 % 512].store(*value, Ordering::Release);
            }
            arm.log.clear();
            arm.took[usize::from(cold)] += (arm.run)(&boot.events, &mut arm.log, cold.then_some(&mut others));
        }
        let flushes = boot.events.iter().filter(|e| matches!(e, Event::Flush(Flush::Page { .. }))).count();
        for (part, asked) in arms.as_chunks_mut::<3>().0.iter_mut().zip(&mut asked) {
            let [_, old, new] = part;
            asked[usize::from(cold)] += if old.part == Part::Flushes { flushes } else { old.log.len() } as u64;
            assert_eq!(new.log.len(), old.log.len());
            // The shortcuts have large pages now, where they had no answer.
            let had_none = old.part == Part::Finds;
            let differ = |(new, old): &(&u64, &u64)| new != old && !(had_none && **old == 0);
            new.other += new.log.iter().zip(&old.log).filter(differ).count() as u64;
        }
    }
    for (part, [hot, cold]) in arms.as_chunks::<3>().0.iter().zip(asked) {
        println!("{} times {:?}", hot + cold, part[0].part);
        for arm in &part[1..] {
            let ns = |i: usize, n: u64| (arm.took[i].as_secs_f64() - part[0].took[i].as_secs_f64()) * 1e9 / n as f64;
            let boot = ns(0, hot) * (hot + cold) as f64 / 1e9;
            println!("  {}: {:.2} ns hot, {:.2} ns cold, {boot:.3} s a boot", arm.name, ns(0, hot), ns(1, cold));
        }
        assert_eq!(part[2].other, 0, "other answers");
    }
}

/// Why a TLB with half the slots has other answers. The record tells what the tables hold only where the boot's own TLB missed. Where that
/// one hit and a smaller one misses, the smaller one reads tables that nobody brought up to date.
///
/// `Fed` puts the old one's page there in that case, and in no other, so every question has an answer that the record knows.
#[test]
#[ignore = "needs a record"]
fn why_a_smaller_tlb_differs() {
    let Some(mut boot) = Boot::open() else { return };
    let memory = Memory::new(Arc::new(GuestRam::sparse(0, 2 << 30).expect("RAM")));
    let paging_of = |s: &CpuState| Paging::new(Cpu { physical_bits: 40, huge_pages: true }, s.cr0, s.cr3, s.cr4, s.msr.efer, s.rflags);
    let mut s = super::tests::kernel();
    s.cr4 |= emu_x86cpu::cr4::PCIDE;
    let mut old = Tlb::new();
    let mut half = [tlb::Tlb::<512>::new(), tlb::Tlb::<512>::new()];
    let mut finds = [shortcuts::Shortcuts::new(), shortcuts::Shortcuts::new()];
    let mut old_finds = Shortcuts::new();
    // Pages that came from tables while the old one hit: an answer from one of them is that read's, however late.
    let mut unknown: std::collections::HashSet<(u64, u16)> = std::collections::HashSet::new();
    let (mut asked, mut differ, mut of_unknown, mut fed_differ, mut fed, mut at_once, mut wrong_walk) =
        (0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
    while boot.fill(1 << 18) {
        for (at, value) in &boot.before {
            memory.words(*at).expect("RAM")[*at as usize / 8 % 512].store(*value, Ordering::Release);
        }
        for event in &boot.events {
            let (va, cr3, write, area) = match *event {
                Event::Page { va, cr3, write, .. } => (va, cr3, write, false),
                Event::Area { va, cr3, write } => (va, cr3, write, true),
                Event::Insert { .. } => continue,
                Event::Flush(what) => {
                    old.flush(what);
                    old_finds.forget();
                    for (tlb, finds) in half.iter_mut().zip(&mut finds) {
                        tlb.flush(what);
                        finds.forget();
                    }
                    continue;
                }
                Event::Store { at, value } => {
                    memory.words(at).expect("RAM")[at as usize / 8 % 512].store(value, Ordering::Release);
                    continue;
                }
            };
            let access = Access { kind: if write { Operation::Write } else { Operation::Read }, by: By::Supervisor };
            s.cr3 = cr3;
            let (paging, pcid) = (paging_of(&s), current_pcid(s.cr3, s.cr4));
            let walked = || match walk(&mut &memory, &paging, va, access) {
                Outcome::Mapped(page) => Some(page),
                _ => None,
            };
            asked += 1;
            let mut from_old_tlb = false;
            let first = if area { old_finds.find(&memory, &paging, va, access) } else { None };
            let answer = first.or_else(|| {
                if let Some(page) = old.find(va, pcid).filter(|page| usable(&paging, *page, access)) {
                    from_old_tlb = true;
                    return Some(page);
                }
                let page = old_finds.find(&memory, &paging, va, access).or_else(walked)?;
                old.insert(va, pcid, page);
                Some(page)
            });
            let key = (va >> 12, pcid);
            let mut news = [None; 2];
            for (i, (tlb, finds)) in half.iter_mut().zip(&mut finds).enumerate() {
                let first = if area { finds.find(&memory, &paging, va, access) } else { None };
                news[i] = first.or_else(|| {
                    if let Some(page) = tlb.usable(va, pcid, &paging, access) {
                        return Some(page);
                    }
                    let page = if i == 1 && from_old_tlb {
                        fed += 1;
                        answer
                    } else {
                        finds.find(&memory, &paging, va, access).or_else(walked)
                    };
                    if i == 0 {
                        // What the tables say at this moment, from the root.
                        wrong_walk += u64::from(page.map(|p| physical(p, va)) != walked().map(|p| physical(p, va)));
                        if from_old_tlb {
                            unknown.insert(key);
                            at_once += u64::from(page.map(|p| physical(p, va)) != answer.map(|p| physical(p, va)));
                        } else {
                            unknown.remove(&key);
                        }
                    }
                    let page = page?;
                    tlb.insert(va, pcid, page);
                    Some(page)
                });
            }
            let [plain, fed] = news.map(|page| page.map(|p| physical(p, va)));
            let answer = answer.map(|p| physical(p, va));
            if plain != answer {
                differ += 1;
                of_unknown += u64::from(unknown.contains(&key));
            }
            fed_differ += u64::from(fed != answer);
        }
    }
    println!(
        "WHY: {asked} questions; 512 slots: {differ} other answers, {of_unknown} of them of a page that it read while the old TLB still had it, {at_once} at that read, {wrong_walk} that a walk of the tables doesn't give"
    );
    println!("WHY: 512 slots, given the old TLB's page in those {fed} cases: {fed_differ} other answers");
    assert_eq!(fed_differ, 0);
}
