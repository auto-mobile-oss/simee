use std::collections::HashMap;

use super::*;

/// A stub as the requests made of it leave it: page address to memory offset and protection.
#[derive(Default)]
struct Fake {
    pages: BTreeMap<u64, (u64, u8)>,
    requests: usize,
    /// Refuses a mapping once it holds this many pages.
    room: Option<usize>,
    refuses_unmap: bool,
}

impl Host for Fake {
    fn map(&mut self, address: u64, len: u64, mapping: Mapping) -> bool {
        self.requests += 1;
        assert!(len <= MOST && len > 0);
        if self.room.is_some_and(|room| self.pages.len() + (len / PAGE) as usize > room) {
            return false;
        }
        for at in (0..len).step_by(PAGE as usize) {
            self.pages.insert(address + at, (mapping.offset + at, mapping.prot));
        }
        true
    }

    fn protect(&mut self, address: u64, len: u64, mapping: Mapping) -> bool {
        self.requests += 1;
        for at in (0..len).step_by(PAGE as usize) {
            self.pages.get_mut(&(address + at)).expect("mapped").1 = mapping.prot;
        }
        true
    }

    fn unmap(&mut self, address: u64, len: u64) -> bool {
        self.requests += 1;
        assert!(len <= MOST && len > 0);
        if self.refuses_unmap {
            return false;
        }
        for at in (0..len).step_by(PAGE as usize) {
            self.pages.remove(&(address + at));
        }
        true
    }
}

type Tables = HashMap<u64, Translated>;

fn page(offset: u64, prot: u8) -> Translated {
    Translated::Page(Mapping { offset, prot, shift: 12, global: false })
}

fn of(tables: &Tables) -> impl FnMut(u64) -> Translated {
    |at| tables.get(&at).copied().unwrap_or(Translated::Nothing)
}

/// What the stub has is what the tables say of those pages.
fn agrees(stub: &Fake, held: &Pages, tables: &Tables) {
    assert_eq!(stub.pages.len(), held.len());
    for (at, (offset, prot)) in &stub.pages {
        let Translated::Page(now) = of(tables)(*at) else { panic!("{at:#x} is mapped and the tables have nothing") };
        assert_eq!((*offset, *prot), (now.offset, now.prot), "{at:#x}");
    }
}

const AT: u64 = 0x40_0000;

#[test]
fn a_fault_maps_the_page_and_those_around_it_in_as_few_requests_as_they_are() {
    let mut tables = Tables::new();
    for i in 0..8 {
        tables.insert(AT + i * PAGE, page(i * PAGE, READ | WRITE));
    }
    tables.insert(AT + 8 * PAGE, page(0x100_000, READ));
    tables.insert(AT + 9 * PAGE, Translated::Elsewhere);
    let (mut stub, mut held) = (Fake::default(), Pages::default());
    assert_eq!(held.fault(&mut stub, AT + 2 * PAGE + 5, &mut of(&tables)), Fault::Mapped);
    assert_eq!((held.len(), stub.requests), (9, 2));
    agrees(&stub, &held, &tables);
    // A second fault there is the guest's: a write of a read only page.
    assert_eq!(held.fault(&mut stub, AT + 8 * PAGE, &mut of(&tables)), Fault::Guest);
    assert_eq!(held.fault(&mut stub, AT + 9 * PAGE, &mut of(&tables)), Fault::Elsewhere);
    assert_eq!(held.fault(&mut stub, AT + 10 * PAGE, &mut of(&tables)), Fault::Guest);
    // Writable now, with no invalidation: found at the fault.
    tables.insert(AT + 8 * PAGE, page(0x100_000, READ | WRITE));
    assert_eq!(held.fault(&mut stub, AT + 8 * PAGE, &mut of(&tables)), Fault::Mapped);
    agrees(&stub, &held, &tables);
}

#[test]
fn an_invalidation_leaves_only_what_the_tables_still_have() {
    let mut tables: Tables = (0..16).map(|i| (AT + i * PAGE, page(i * PAGE, READ | WRITE))).collect();
    let (mut stub, mut held) = (Fake::default(), Pages::default());
    assert_eq!(held.fault(&mut stub, AT, &mut of(&tables)), Fault::Mapped);

    // By address: the other pages aren't looked at.
    tables.remove(&(AT + PAGE));
    tables.insert(AT + 2 * PAGE, page(0x200_000, READ | WRITE));
    tables.insert(AT + 3 * PAGE, page(3 * PAGE, READ));
    for i in 1..4 {
        held.invalidated_in(&mut stub, AT + i * PAGE + 8, AT + i * PAGE + 8, &mut of(&tables)).expect("done");
    }
    assert_eq!(stub.pages.get(&(AT + PAGE)), None);
    // Other memory is not put there before guest code asks for it.
    assert_eq!(stub.pages.get(&(AT + 2 * PAGE)), None);
    assert_eq!(stub.pages.get(&(AT + 3 * PAGE)), Some(&(3 * PAGE, READ)));
    agrees(&stub, &held, &tables);

    // Of the whole space: a fork write-protects, an exit takes everything.
    for i in 0..16 {
        if let Some(Translated::Page(m)) = tables.get_mut(&(AT + i * PAGE)) {
            m.prot = READ;
        }
    }
    held.invalidated(&mut stub, &mut of(&tables)).expect("done");
    agrees(&stub, &held, &tables);
    tables.clear();
    let before = stub.requests;
    held.invalidated(&mut stub, &mut of(&tables)).expect("done");
    assert!(held.is_empty() && stub.pages.is_empty());
    assert!(stub.requests - before <= 2, "what follows each other goes in one request");
}

#[test]
fn an_invalidation_of_a_blocks_address_takes_the_whole_block() {
    let block = |offset| Translated::Page(Mapping { offset, prot: READ, shift: 21, global: false });
    let at = 0x80_0000;
    let tables: Tables = [at, at + 0x1f_f000].map(|a| (a, block(a - at))).into();
    let (mut stub, mut held) = (Fake::default(), Pages::default());
    assert_eq!(held.fault(&mut stub, at, &mut of(&tables)), Fault::Mapped);
    assert_eq!(held.fault(&mut stub, at + 0x1f_f000, &mut of(&tables)), Fault::Mapped);
    held.invalidated_in(&mut stub, at + 0x10_0000, at + 0x10_0000, &mut of(&Tables::new())).expect("done");
    assert!(stub.pages.is_empty());
}

#[test]
fn code_that_may_now_run_is_mapped_anew() {
    let mut tables: Tables = [(AT, page(0, READ | WRITE))].into();
    let (mut stub, mut held) = (Fake::default(), Pages::default());
    assert_eq!(held.fault(&mut stub, AT, &mut of(&tables)), Fault::Mapped);
    tables.insert(AT, page(0, READ | EXEC));
    held.invalidated_in(&mut stub, AT, AT, &mut of(&tables)).expect("done");
    assert!(stub.pages.is_empty());
    assert_eq!(held.fault(&mut stub, AT, &mut of(&tables)), Fault::Mapped);
    held.forget_code(&mut stub).expect("done");
    assert!(stub.pages.is_empty());
}

#[test]
fn a_full_stub_starts_over_and_one_that_cant_unmap_is_broken() {
    let tables: Tables = (0..48).map(|i| (AT + i * PAGE, page(i * PAGE, READ))).collect();
    let (mut stub, mut held) = (Fake { room: Some(20), ..Fake::default() }, Pages::default());
    assert_eq!(held.fault(&mut stub, AT, &mut of(&tables)), Fault::Mapped);
    assert_eq!(held.fault(&mut stub, AT + 16 * PAGE, &mut of(&tables)), Fault::Mapped);
    assert_eq!(held.len(), 1);
    agrees(&stub, &held, &tables);
    stub.refuses_unmap = true;
    assert_eq!(held.invalidated(&mut stub, &mut of(&Tables::new())), Err(Broken));
}

#[test]
fn an_invalidation_of_a_range_looks_up_the_pages_in_it_alone() {
    let mut tables: Tables = (0..48).map(|i| (AT + i * PAGE, page(i * PAGE, READ))).collect();
    let (mut stub, mut held) = (Fake::default(), Pages::default());
    for i in [0, 16, 32] {
        assert_eq!(held.fault(&mut stub, AT + i * PAGE, &mut of(&tables)), Fault::Mapped);
    }
    tables.clear();
    let mut looked = Vec::new();
    let mut translate = |at| {
        looked.push(at);
        Translated::Nothing
    };
    held.invalidated_in(&mut stub, AT + 4 * PAGE, AT + 20 * PAGE, &mut translate).expect("done");
    assert_eq!(looked, (4..=20).map(|i| AT + i * PAGE).collect::<Vec<_>>());
    assert_eq!((held.len(), stub.pages.len()), (31, 31));
    assert!(!held.holds_global());
}

#[test]
fn a_global_page_is_told_apart() {
    let global = Translated::Page(Mapping { offset: 0, prot: READ, shift: 12, global: true });
    let tables: Tables = [(AT, global)].into();
    let (mut stub, mut held) = (Fake::default(), Pages::default());
    assert_eq!(held.fault(&mut stub, AT, &mut of(&tables)), Fault::Mapped);
    assert!(held.holds_global());
}

#[test]
fn a_fault_looks_up_as_many_pages_as_it_is_told_to() {
    let tables: Tables = (0..256).map(|i| (AT + i * PAGE, page(i * PAGE, READ | WRITE))).collect();
    for (around, held_after) in [(1, 1), (16, 16), (64, 64), (100, 64), (0, 1)] {
        let (mut stub, mut held) = (Fake::default(), Pages::around(around));
        assert_eq!(held.fault(&mut stub, AT + 70 * PAGE, &mut of(&tables)), Fault::Mapped);
        assert_eq!((held.len(), stub.requests), (held_after, 1), "around {around}");
        // Aligned to the number of pages: the fault's page is among them.
        assert!(stub.pages.contains_key(&(AT + 70 * PAGE)));
        agrees(&stub, &held, &tables);
    }
}
