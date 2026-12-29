//! What an area drops, compared after each of many random operations with a plain model that looks at every entry of every table, and
//! what has to be true of its tables at any time.

use std::collections::{BTreeMap, HashMap};

use emu_hvf::GuestRam;
use emu_x86cache::{BlockId, CacheId};
use emu_x86walk::{Page, Size, offset_mask};

use super::*;
use crate::second::{MOST_SETS, SETS, Slot};

/// Reproducible, and good enough (Knuth's MMIX).
struct Random(u64);

impl Random {
    fn next(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
        (self.0 >> 33) % n
    }

    fn one_in(&mut self, n: u64) -> bool {
        self.next(n) == 0
    }
}

const KERNEL: u64 = 0xffff_8880_0000_0000;
const TABLES: [Option<usize>; 9] = [None, Some(0), Some(1), Some(2), Some(3), Some(4), Some(5), Some(6), Some(7)];

/// All that is in the tables that only this thread uses.
#[derive(Clone, PartialEq)]
struct Tables {
    second: Vec<Option<Slot>>,
    /// Of each page with a number, by its table and slot.
    pages: HashMap<(Option<usize>, usize), (u64, u32)>,
    /// The page that each slot had before that one, if it is kept for its jumps.
    aside: HashMap<(Option<usize>, usize), (u64, u32)>,
    /// Each jump, by its table and entry.
    jumps: HashMap<(Option<usize>, usize), [u64; 2]>,
}

fn tables(area: &Area) -> Tables {
    let second = (0..area.second.slots()).map(|i| area.second.get(i)).collect();
    let (mut pages, mut aside, mut jumps) = (HashMap::new(), HashMap::new(), HashMap::new());
    for table in TABLES {
        let code = table.map_or(&area.kernel, |view| &area.views[view].code);
        let (view, _, from) = area.code_tables(table);
        for i in 0..area::PAGES {
            let (page, number) = (code.at(i).page, area.page_number(table, i));
            assert_eq!(page != 0, number != 0, "a page and its number go together");
            if page != 0 {
                pages.insert((table, i), (page, number));
            }
            if let Some((it, number)) = code.aside(i) {
                assert!(page != 0 && it.page != 0 && number != 0 && (it.page ^ page) & PAGE_MASK != 0, "another page beside one");
                aside.insert((table, i), (it.page, number));
            }
            // SAFETY: an entry of the area's tables, between two operations.
            let jump = unsafe { area.pages.view(view).add(from + 16 * i).cast::<[u64; 2]>().read() };
            if jump[0] != empty_jump(i) {
                jumps.insert((table, i), jump);
            }
        }
    }
    Tables { second, pages, aside, jumps }
}

/// What a group's check left in a slot: for which page, whether it was one for writes, and the kinds of page it could reach.
type Groups = [Option<(u64, bool, u64)>; area::GROUPS];

/// What must hold between any two operations.
fn check(area: &Area, now: &Tables, groups: &Groups) {
    let (mut local, mut near) = (0, Vec::new());
    for (i, slot) in now.second.iter().enumerate() {
        let is_local = slot.is_some_and(|s| s.has(flag::KERNEL) && !s.has(flag::GLOBAL));
        assert_eq!(area.second.locals.next(i) == Some(i), is_local);
        local += u32::from(is_local);
        near.extend(slot.filter(|s| s.size() != Size::Small));
    }
    assert_eq!(area.second.local, local);
    for s in near {
        assert_eq!(area.second.candidates(s.va() ^ 0x1000, s.space()), 0..area.second.slots(), "a piece of a larger page: {s:x?}");
    }
    // Whatever a first table has came from the second, for the space of the process that finds it there.
    let mut found: HashMap<u64, Vec<&Slot>> = HashMap::new();
    for s in now.second.iter().flatten() {
        found.entry(s.va()).or_default().push(s);
    }
    let copied = |va: u64, write: bool, host: u64, space: u16, kind: u64| {
        let ok = found.get(&va).into_iter().flatten().any(|s| {
            (s.has(flag::GLOBAL) || s.space() == space) && s.has(kind) && s.host & PAGE_MASK == host && (!write || s.has(flag::WRITABLE))
        });
        assert!(ok, "a copy of nothing: {va:#x} in space {space}, {kind:#x}");
    };
    for view in 0..VIEWS {
        // Of a view that nobody has only its emptying is left to do.
        let space = area.owners.0[view];
        for (table, kind) in [(area::KERNEL_TLB, flag::KERNEL), (area::USER_TLB, flag::USER), (area::BOTH_TLB, flag::KERNEL | flag::USER)] {
            if if table == area::KERNEL_TLB { view != area.view } else { space == 0 } {
                continue;
            }
            for i in 0..area::TLB_ENTRIES {
                let at = table + (i * emu_x86math::ENTRY) as usize;
                // SAFETY: as above.
                let [read, write, host, _] = unsafe { area.pages.view(view).add(at).cast::<[u64; 4]>().read() };
                if read != empty_tag(i) {
                    copied(read, write == read, host, space, kind);
                } else {
                    assert_eq!(write, empty_tag(i));
                }
            }
        }
    }
    for (which, kind) in [flag::KERNEL, flag::USER].into_iter().enumerate() {
        let tag = area.get(area::STACK_ENTRY[which]);
        let (host, difference) = (area.get(area::STACK_ENTRY[which] + 16), area.get(area::STACK_ENTRY[which] + 24));
        if tag != area::KEPT_EMPTY {
            copied(tag, true, host, area.owners.0[area.view], kind);
            assert_eq!(difference, host.wrapping_sub(tag));
        } else {
            assert_eq!(difference, area::NOWHERE);
        }
    }
    // An access that comes after any operation goes where an entry leads, or nowhere.
    for (n, group) in groups.iter().enumerate() {
        let difference = area.get(area::GROUP + 8 * n);
        if let Some((va, write, kind)) = *group
            && difference != area::NOWHERE
        {
            copied(va, write, difference.wrapping_add(va), area.owners.0[area.view], kind);
        }
    }
    for ((table, _), (page, _)) in now.pages.iter().chain(&now.aside) {
        assert!(page & flag::GLOBAL != 0 || table.map_or(&area.kernel, |view| &area.views[view].code).local);
    }
    for ((table, i), [va, _]) in &now.jumps {
        // Anywhere in its two lines, but once.
        let first = area::jump_offset(*va) / 16;
        let places: Vec<usize> = [0, area::jump_other(*va) / 16].iter().flat_map(|l| (0..4).map(move |way| first ^ l ^ way)).collect();
        assert!(places.contains(i), "{va:#x} at {i}");
        assert!(places.iter().all(|at| at == i || now.jumps.get(&(*table, *at)).is_none_or(|[other, _]| other != va)));
        let slot = (*table, area::page_offset(*va) / 4);
        let mut pages = [now.pages.get(&slot), now.aside.get(&slot)].into_iter().flatten();
        assert!(pages.any(|(page, _)| (page ^ va) & PAGE_MASK == 0), "a jump to {va:#x}, whose page has no number");
    }
}

/// What the miss stub does for an access that `user` code makes, or the kernel's with `both` kinds of page in reach. The entry's page, if
/// there is one, whether it may be written, and the host's page less the guest's.
fn miss(area: &mut Area, va: u64, user: bool, both: bool, kept: bool) -> Option<(u64, bool, u64)> {
    let space = area.spaces[usize::from(area.pcid)];
    let set = area.second.set_of(va, space);
    let slot = (set * WAYS..(set + 1) * WAYS)
        .filter_map(|i| area.second.get(i))
        .find(|s| s.va() == va & PAGE_MASK && (s.has(flag::GLOBAL) || s.space() == space));
    let s = slot.filter(|s| both || s.has(flag::USER) == user)?;
    let table = if both { area::BOTH_TLB } else { [area::KERNEL_TLB, area::USER_TLB][usize::from(user)] };
    let offset = tlb_offset(va, TLB_MASK);
    let at = table + offset as usize;
    let writable = s.has(flag::WRITABLE);
    area.put(at, s.va());
    area.put(at + 8, if writable { s.va() } else { empty_tag(offset / emu_x86math::ENTRY) });
    area.put(at + 16, s.host & PAGE_MASK);
    if both {
        area.put32(own::BOTH, 1);
    }
    if kept && writable && !(both && s.has(flag::USER)) {
        let at = area::STACK_ENTRY[usize::from(s.has(flag::USER))];
        area.put(at, s.va());
        area.put(at + 8, s.va());
        area.put(at + 16, s.host & PAGE_MASK);
        area.put(at + 24, (s.host & PAGE_MASK).wrapping_sub(s.va()));
    }
    Some((s.va(), writable, (s.host & PAGE_MASK).wrapping_sub(s.va())))
}

/// The addresses are few, so that they meet: neighbors in small, large and huge pages, both ends of the address space, and pages that
/// share a place in one table or all of them.
fn address(r: &mut Random) -> u64 {
    let region = [0, 0x7f12_3440_0000, 0x7f12_3460_0000, 0x7f12_7440_0000, KERNEL, KERNEL | 0x20_0000, KERNEL | 0x4000_0000, !0 << 21];
    let region = region[r.next(8) as usize];
    region | [0, 0x1000, 0x2000, 0x5000, 0x10_0000, 0x1f_f000][r.next(6) as usize] | (r.next(64) * 0x41)
}

fn page(r: &mut Random, va: u64, globals: bool) -> Page {
    let size = [Size::Small, Size::Small, Size::Large, Size::Huge][r.next(4) as usize];
    let user = if va >> 63 == 0 { !r.one_in(16) } else { r.one_in(16) };
    let global = globals && if user { r.one_in(32) } else { !r.one_in(4) };
    let frame = (r.next(8) << 30 | r.next(4) << 21 | r.next(16) << 12) & !offset_mask(size);
    Page { frame, size, writable: true, user, no_execute: false, global, dirty: true }
}

/// How often each kind of thing was dropped by each operation, so that a test knows that it saw it.
type Dropped = BTreeMap<(&'static str, &'static str), u32>;

fn run(seed: u64, times: u32, globals: bool, pcids: u64, dropped: &mut Dropped) {
    let mut r = Random(seed);
    let mut area = Area::new(&Model::ANDROID).expect("an area");
    let remote = area.remote();
    let ram = || Memory::new(Arc::new(GuestRam::new(0, 1 << 14).expect("RAM")));
    let mut memory = ram();
    assert!(!area.obey(&memory));
    // As after a run: jumps are kept only for one code memory.
    let of = CacheId::new();
    (area.code, area.here.code) = (Some(of), 0..1 << 32);
    let mut last = address(&mut r);
    let mut groups = [None; area::GROUPS];
    let mut dice = area.dice;
    for step in 0..times {
        let before = tables(&area);
        let differences = |area: &Area| std::array::from_fn::<u64, { area::GROUPS }, _>(|n| area.get(area::GROUP + 8 * n));
        let slots = differences(&area);
        let mut then = before.clone();
        let va = if r.one_in(3) { last } else { address(&mut r) };
        last = va;
        let pcid = if r.one_in(2) { area.pcid } else { r.next(pcids) as u16 };
        let (spaces, owners, current, view) = (area.spaces.clone(), area.owners.0, area.pcid, area.view);
        let space = spaces[usize::from(pcid)];
        let (next_space, local) = (area.next_space, area.kernel.local);
        // What the operation has to drop, by the rules of `emu_x86walk::tlb::drops`: entries, and pages of a table with their jumps.
        type Goes<'a> = (Box<dyn Fn(&Slot) -> bool + 'a>, Box<dyn Fn(Option<usize>, u64) -> bool + 'a>);
        let nothing = || -> Goes<'_> { (Box::new(|_| false), Box::new(|_, _| false)) };
        let mut exact = true;
        let (what, (entry_goes, page_goes)): (&str, Goes<'_>) = match r.next(32) {
            0..=9 => {
                let (page, writable) = (page(&mut r, va, globals), !r.one_in(3));
                let host = HostPage { address: 1 << 40 | (physical(page, va) & PAGE_MASK) as usize, stamp: memory.stamp() };
                area.insert(va, Entry { base: va & !offset_mask(page.size), pcid, page }, host, writable);
                // It replaces what answers for the address, and may put one other in its set out.
                then.second = tables(&area).second;
                let (set, space) = (area.second.set_of(va, area.spaces[usize::from(pcid)]), area.spaces[usize::from(pcid)]);
                let answers = |s: &Slot| s.va() == va & PAGE_MASK && (s.has(flag::GLOBAL) || s.space() == space);
                assert_eq!(then.second[set * WAYS..(set + 1) * WAYS].iter().flatten().filter(|s| answers(s)).count(), 1);
                let gone = (0..area.second.slots()).filter(|i| before.second[*i].is_some() && before.second[*i] != then.second[*i]);
                assert!(area.next_space < next_space || gone.into_iter().all(|i| i / WAYS == set), "step {step}: another set changed");
                ("insert", nothing())
            }
            10..=14 => {
                let user = r.one_in(2);
                // Often one with the same slot as another page, or the very one that is aside there.
                let mix = r.next(area::PAGES as u64) as usize;
                let any = |of: &HashMap<(Option<usize>, usize), (u64, u32)>| {
                    of.iter().filter(|((t, _), _)| *t == user.then_some(view)).min_by_key(|((_, slot), _)| slot ^ mix).map(|(_, it)| *it)
                };
                let (one, back) = match r.next(4) {
                    0 => (None, any(&then.aside)),
                    1 => (any(&then.pages).map(|(page, _)| page ^ (1 + r.next(3)) << 24), None),
                    _ => (None, None),
                };
                let va = one.or(back.map(|(page, _)| page)).map_or(va, |page| page & PAGE_MASK | va & !PAGE_MASK);
                last = va;
                let slot = (user.then_some(view), area::page_offset(va) / 4);
                let mut page = page(&mut r, va, globals);
                if let Some((flags, _)) = back {
                    page.size = crate::held::page_size(flags);
                    page.global = flags & flag::GLOBAL != 0;
                    page.user = flags & flag::USER != 0;
                    page.frame &= !offset_mask(page.size);
                }
                let key = Key { pc: va, frame: physical(page, va) & PAGE_MASK, mode: CodeMode(if user { 12 } else { 0 }) };
                assert_eq!(key.mode.cpl() == 3, user);
                let id = back.map_or(1 + r.next(3) as u32, |(_, number)| number);
                let table = area.table_for(key.mode);
                let entry = Entry { base: va & !offset_mask(page.size), pcid: current, page };
                area.set_page(&key, entry, PageId(id));
                let new = (va & PAGE_MASK | flags_of(entry), id);
                assert_eq!(slot, (table, area::page_offset(va) / 4));
                let old = then.pages.insert(slot, new).filter(|old| *old != new);
                // Another page goes aside with its jumps, and what was there comes back or goes.
                let gone = match old {
                    Some(old) if (old.0 ^ new.0) & PAGE_MASK != 0 => then.aside.insert(slot, old).filter(|it| *it != new),
                    old => old,
                };
                if old.is_some_and(|old| (old.0 ^ new.0) & PAGE_MASK != 0) {
                    let what = if gone.is_some() { "put out" } else { "aside" };
                    *dropped.entry(("a page", what)).or_default() += 1;
                    if before.aside.get(&slot) == Some(&new) {
                        *dropped.entry(("a page", "back")).or_default() += 1;
                    }
                }
                if let Some((page, _)) = gone {
                    then.jumps.retain(|(t, _), [va, _]| *t != table || (*va ^ page) & PAGE_MASK != 0);
                }
                // Now and then more than two lines have room for, of which each is the other one for some addresses of the other.
                let (many, two_lines) = if r.one_in(8) { (24, true) } else { (r.next(4), false) };
                let low = r.next(64);
                for _ in 0..many {
                    let pc = if two_lines {
                        let line = if r.one_in(2) { 0 } else { area::jump_other(low) as u64 };
                        (va & !63 | if r.one_in(3) { low } else { r.next(64) }) ^ line
                    } else {
                        va & PAGE_MASK | r.next(4096)
                    };
                    let block = Block { of, id: BlockId(0), entry: r.next(1 << 20) as u32 };
                    area.set_jump(&Key { pc, ..key }, block);
                    // To where it is, or an empty place of its first line, or the first. Then one of that line goes to the other of its lines, and
                    // what was in the first place to where that was.
                    let line = |first: usize| std::array::from_fn::<_, 4, _>(|way| (table, first ^ way));
                    let first = area::jump_offset(pc) / 16;
                    let [first, other] = [line(first), line(first ^ (area::jump_other(pc) / 16))];
                    let there = first.iter().chain(&other).find(|k| then.jumps.get(k).is_some_and(|[va, _]| *va == pc));
                    let to = there.or_else(|| first.iter().find(|k| !then.jumps.contains_key(k))).copied();
                    let to = to.unwrap_or_else(|| {
                        *dropped.entry(("a jump", "full line")).or_default() += 1;
                        let from = first[roll(&mut dice)];
                        let (was, moves) = (then.jumps[&first[0]], then.jumps[&from]);
                        let other = line(from.1 ^ (area::jump_other(moves[0]) / 16));
                        let to = other.iter().find(|k| !then.jumps.contains_key(k)).copied().unwrap_or_else(|| {
                            *dropped.entry(("a jump", "full other line")).or_default() += 1;
                            other[roll(&mut dice)]
                        });
                        then.jumps.insert(to, moves);
                        then.jumps.insert(from, was);
                        first[0]
                    });
                    then.jumps.insert(to, [pc, u64::from(key.mode.0) | u64::from(block.entry) << 32]);
                }
                // Not to a page without a number.
                area.set_jump(&Key { pc: va ^ 1 << 40, ..key }, Block { of, id: BlockId(0), entry: 0 });
                ("a page and jumps", nothing())
            }
            15..=20 => {
                let global = !r.one_in(3);
                area.flush(if global { Flush::Page { va, pcid } } else { Flush::PageNotGlobal { va, pcid } });
                let entry = move |s: &Slot| s.answers(va, space) && (global || !s.has(flag::GLOBAL));
                let page = move |table: Option<usize>, page: u64| {
                    let mine = table.map_or(pcid == current, |view| space != 0 && owners[view] == space);
                    (page ^ va) & !offset_mask(crate::held::page_size(page)) & PAGE_MASK == 0
                        && if page & flag::GLOBAL != 0 { global } else { mine }
                };
                ("flush a page", (Box::new(entry), Box::new(page)))
            }
            21 | 22 => {
                area.flush(Flush::Pcid(pcid));
                let entry = move |s: &Slot| space != 0 && s.has(flag::KERNEL) && !s.has(flag::GLOBAL) && s.space() == space;
                // All of the kernel's go when some aren't global.
                let page = move |table: Option<usize>, _| pcid == current && (table == Some(view) || table.is_none() && local);
                assert_eq!(area.spaces[usize::from(pcid)] != 0, pcid == current);
                ("flush a PCID", (Box::new(entry), Box::new(page)))
            }
            23 if r.one_in(4) => {
                let all = r.one_in(2);
                area.flush(if all { Flush::All } else { Flush::NotGlobal });
                let gone = |s: &Slot| all || s.has(flag::KERNEL) && !s.has(flag::GLOBAL);
                assert!(!(0..area.second.slots()).filter_map(|i| area.second.get(i)).any(|s| gone(&s)));
                exact = false;
                ("flush all", nothing())
            }
            24..=26 => {
                area.select(pcid);
                assert_eq!(area.owners.0[area.view], area.spaces[usize::from(pcid)]);
                exact = false;
                if space == 0 || !owners.contains(&space) {
                    let now = tables(&area);
                    assert!(!now.pages.keys().chain(now.jumps.keys()).any(|(table, _)| *table == Some(area.view)), "another's code");
                }
                // What a new process finds: no other's entry, by `check`, and of code only the kernel's global pages.
                if pcid != current {
                    assert!(tables(&area).pages.iter().all(|((t, _), (page, _))| t.is_some() || page & flag::GLOBAL != 0));
                }
                ("select", nothing())
            }
            27 => {
                // From another thread, one page's or more than are kept apart.
                let many = r.one_in(8);
                let frame =
                    before.second.iter().flatten().map(|s| s.host).nth(r.next(8) as usize).map_or(0, |h| h & PAGE_MASK & !(1 << 40));
                for i in 0..if many { MOST_FRAMES as u64 + 1 } else { 1 } {
                    remote.clear_write_tags(frame + (i << 32));
                }
                assert!(!area.obey(&memory));
                let goes = |s: &Slot| many || s.host & PAGE_MASK & !(1 << 40) == frame;
                for (was, now) in before.second.iter().zip(&tables(&area).second) {
                    match (was, now) {
                        (Some(was), Some(now)) if goes(was) => {
                            assert!(!now.has(flag::WRITABLE) && (now.va(), now.space()) == (was.va(), was.space()));
                            assert_eq!(now.host, was.host & !flag::WRITABLE);
                            *dropped.entry(("write tags", "entry")).or_default() += u32::from(was.has(flag::WRITABLE));
                        }
                        _ => assert!(was == now, "step {step}: not that page's"),
                    }
                }
                then.second = tables(&area).second;
                ("take write tags", nothing())
            }
            28 if r.one_in(4) => {
                // Blocks were removed: nothing here leads into one afterwards, and the CPU serializes before it runs another.
                area.put(own::RETURN_SP, 0);
                area.mark.wanted = false;
                remote.forget();
                assert!(!area.obey(&memory));
                assert!(area.mark.wanted && area.get(own::RETURN_SP) == area.here.top as u64);
                *dropped.entry(("forget", "jump")).or_default() += then.jumps.len() as u32;
                then.jumps.clear();
                then.aside.clear();
                ("forget jumps", nothing())
            }
            29 if r.one_in(16) => {
                area.forget_code();
                *dropped.entry(("other code", "page")).or_default() += then.pages.len() as u32;
                then.pages.clear();
                then.aside.clear();
                then.jumps.clear();
                ("other code", nothing())
            }
            30 if r.one_in(16) => {
                area.grow();
                let now = tables(&area);
                assert_eq!(now.second, vec![None; MOST_SETS * WAYS]);
                *dropped.entry(("grow", "entry")).or_default() += before.second.iter().flatten().count() as u32;
                exact = false;
                ("grow", nothing())
            }
            29 if r.one_in(16) => {
                // A mapping went away: no host page from before may be used.
                memory = ram();
                assert!(!area.obey(&memory));
                let now = tables(&area);
                assert!(now.second.iter().all(Option::is_none));
                // The other views are nobody's now, and emptied when they get an owner.
                assert_eq!(area.owners.0.iter().filter(|space| **space != 0).count(), 1);
                let reached = |table: Option<usize>| table.is_none_or(|view| view == area.view);
                assert!(!now.pages.keys().chain(now.jumps.keys()).any(|(table, _)| reached(*table)));
                *dropped.entry(("other memory", "entry")).or_default() += before.second.iter().flatten().count() as u32;
                exact = false;
                ("other memory", nothing())
            }
            _ => {
                for _ in 0..8 {
                    let va = address(&mut r);
                    let user = r.one_in(2);
                    let (both, kept) = (!user && r.one_in(3), r.one_in(3));
                    if let Some((va, writable, difference)) = miss(&mut area, va, user, both, kept) {
                        let n = r.next(area::GROUPS as u64) as usize;
                        area.put(area::GROUP + 8 * n, difference);
                        let kind = if both { flag::KERNEL | flag::USER } else { [flag::KERNEL, flag::USER][usize::from(user)] };
                        groups[n] = Some((va, writable && r.one_in(2), kind));
                    }
                }
                ("misses", nothing())
            }
        };
        let now = tables(&area);
        // When the numbers of spaces ran out, all went.
        if exact && area.next_space >= next_space {
            for s in then.second.iter().flatten().filter(|s| entry_goes(s)) {
                let kind = match (s.size(), s.has(flag::GLOBAL)) {
                    (Size::Small, false) => "small entry",
                    (Size::Small, true) => "small global entry",
                    (Size::Large, _) => "large entry",
                    (Size::Huge, _) => "huge entry",
                };
                *dropped.entry((what, kind)).or_default() += 1;
            }
            then.second.iter_mut().for_each(|s| *s = s.filter(|s| !entry_goes(s)));
            let both = then.pages.iter().chain(&then.aside);
            let gone: Vec<_> = both.filter(|((t, _), (page, _))| page_goes(*t, *page)).map(|(k, v)| (k.0, v.0)).collect();
            then.pages.retain(|(t, _), (page, _)| !page_goes(*t, *page));
            then.aside.retain(|(t, _), (page, _)| !page_goes(*t, *page));
            // What was aside is in the slot when the page there went.
            then.aside.retain(|slot, it| {
                let stays = then.pages.contains_key(slot);
                if !stays {
                    then.pages.insert(*slot, *it);
                    *dropped.entry(("a page", "alone")).or_default() += 1;
                }
                stays
            });
            for (_, page) in &gone {
                let kind = match (crate::held::page_size(*page), page & flag::GLOBAL != 0) {
                    (Size::Small, false) => "small page",
                    (Size::Small, true) => "small global page",
                    (Size::Large, _) => "large page",
                    (Size::Huge, _) => "huge page",
                };
                *dropped.entry((what, kind)).or_default() += 1;
            }
            let jumps = then.jumps.len();
            then.jumps.retain(|(t, _), [va, _]| !gone.iter().any(|(table, page)| table == t && (page ^ *va) & PAGE_MASK == 0));
            *dropped.entry((what, "jump")).or_default() += (jumps - then.jumps.len()) as u32;
            assert!(now.second == then.second, "step {step}, {what}: other entries than the model's");
            assert!(now.pages == then.pages, "step {step}, {what} {va:#x}: other pages than the model's");
            assert!(now.aside == then.aside, "step {step}, {what} {va:#x}: other pages aside than the model's");
            assert!(now.jumps == then.jumps, "step {step}, {what} {va:#x}: other jumps than the model's");
        }
        check(&area, &now, &groups);
        if what != "misses" {
            for (was, is) in slots.into_iter().zip(differences(&area)).filter(|(was, _)| *was != area::NOWHERE) {
                assert!(is == was || is == area::NOWHERE);
                *dropped.entry((what, if is == was { "group kept" } else { "group" })).or_default() += 1;
            }
        }
    }
}

#[test]
fn an_area_drops_what_a_plain_model_drops() {
    let mut dropped = Dropped::new();
    for (seed, globals, pcids) in [(1, true, 3), (2, true, 12), (3, false, 4)] {
        run(seed, if cfg!(debug_assertions) { 3000 } else { 20_000 }, globals, pcids, &mut dropped);
    }
    let kinds = ["small entry", "small global entry", "large entry", "huge entry"];
    let kinds = kinds.into_iter().chain(["small page", "small global page", "large page", "huge page", "jump"]);
    let page = kinds.map(|kind| ("flush a page", kind));
    let others = [("flush a PCID", "small entry"), ("flush a PCID", "small page"), ("flush a PCID", "jump")];
    let aside = ["aside", "back", "put out", "alone"].map(|kind| ("a page", kind));
    let others = others.into_iter().chain([("a jump", "full line"), ("a jump", "full other line")]).chain(aside);
    let orders = [("write tags", "entry"), ("forget", "jump"), ("other code", "page"), ("other memory", "entry"), ("grow", "entry")];
    // Whatever takes an entry takes the groups that used it, and most of the others go on.
    let groups =
        ["insert", "flush a page", "flush a PCID", "flush all", "take write tags", "select", "other memory"].map(|what| (what, "group"));
    let kept = ["insert", "flush a page", "take write tags"].map(|what| (what, "group kept"));
    for what in page.chain(others).chain(orders) {
        assert!(dropped.get(&what).is_some_and(|n| *n >= 10), "{what:?} hardly happened: {dropped:?}");
    }
    for what in groups.into_iter().chain(kept) {
        assert!(dropped.contains_key(&what), "{what:?} never happened: {dropped:?}");
    }
}

/// As with a guest that has no global pages: more than are taken out of the kernel's first table one by one, and a few.
#[test]
fn another_process_finds_nothing_of_the_kernels_that_is_not_global() {
    for pages in [1, 1 + u64::from(MOST_LOCALS), 2 + u64::from(MOST_LOCALS), 1000] {
        let mut area = Area::new(&Model::ANDROID).expect("an area");
        area.select(1);
        for i in 0..pages {
            let va = KERNEL | i << 12;
            let page =
                Page { frame: i << 12, size: Size::Small, writable: true, user: false, no_execute: false, global: i == 7, dirty: true };
            area.insert(va, Entry { base: va, pcid: 1, page }, HostPage { address: 1 << 40, stamp: 1 }, true);
            assert!(miss(&mut area, va, false, false, true).is_some());
        }
        area.select(2);
        check(&area, &tables(&area), &Groups::default());
        let left = (0..area::TLB_ENTRIES as usize).filter(|i| area.get(area::KERNEL_TLB + 32 * i) == KERNEL | (*i as u64) << 12).count();
        assert_eq!(left, usize::from(pages == 1 + u64::from(MOST_LOCALS)), "{pages}");
        assert_eq!(area.get(area::STACK_ENTRY[0]), area::KEPT_EMPTY);
    }
}

/// The random addresses hardly fill a set with small pages alone, where only that set is looked at.
#[test]
fn a_page_goes_from_whichever_way_it_is_in() {
    for way in 0..WAYS as u64 {
        let mut area = Area::new(&Model::ANDROID).expect("an area");
        area.select(1);
        let address = |i: u64| KERNEL | (i * SETS as u64 * 4096);
        for i in 0..WAYS as u64 {
            let page =
                Page { frame: i << 12, size: Size::Small, writable: true, user: false, no_execute: false, global: true, dirty: true };
            area.insert(address(i), Entry { base: address(i), pcid: 1, page }, HostPage { address: 1 << 40, stamp: 1 }, true);
        }
        let all = tables(&area).second;
        let first = area.second.set_of(address(0), 1) * WAYS;
        assert!(all[first..first + WAYS].iter().all(Option::is_some), "one set has them all");
        area.flush(Flush::Page { va: address(way), pcid: 1 });
        let left: Vec<u64> = tables(&area).second.iter().flatten().map(Slot::va).collect();
        assert_eq!(left, (0..WAYS as u64).filter(|i| *i != way).map(address).collect::<Vec<_>>());
    }
}

/// Of 16,384 pages in turn, with so many calls of the miss stub for each, two of them for the walk itself: only where many need a walk is the
/// second table larger.
#[test]
fn the_second_table_grows_only_for_misses_that_mostly_walk() {
    for (misses, sets) in [(2, MOST_SETS), (3, MOST_SETS), (4, SETS), (10, SETS)] {
        let mut area = Area::new(&Model::ANDROID).expect("an area");
        area.select(1);
        let insert = |area: &mut Area, i: u64| {
            let page =
                Page { frame: i << 12, size: Size::Small, writable: true, user: true, no_execute: false, global: false, dirty: true };
            area.put(own::MISSES, area.misses() + misses);
            area.insert(i << 12, Entry { base: i << 12, pcid: 1, page }, HostPage { address: 1 << 40, stamp: 1 }, true);
        };
        let pages = (MOST_SETS * WAYS) as u64;
        (0..2 * pages).for_each(|i| insert(&mut area, i % pages));
        assert_eq!((area.second.sets(), area.get32(own::SETS) as usize), (sets, (sets - 1) * 128), "{misses} calls a walk");
        // A larger one has all of them now, and is as it was at first once all is dropped.
        let has = tables(&area).second.iter().flatten().count();
        assert_eq!(has, sets * WAYS);
        area.flush(Flush::All);
        assert_eq!((area.second.sets(), area.get32(own::SETS) as usize), (SETS, (SETS - 1) * 128));
        insert(&mut area, 7);
        assert_eq!(tables(&area).second.iter().flatten().count(), 1);
    }
}
