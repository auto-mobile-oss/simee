use emu_x86walk::tlb::usable;
use emu_x86walk::{Cpu, Cursor, Step, allows, step};

use super::*;

const PAT: u64 = 1 << 7;

/// The combinations of `bits`.
fn all(bits: &[u64]) -> impl Iterator<Item = u64> + '_ {
    (0..1u32 << bits.len()).map(move |n| bits.iter().enumerate().filter(|(i, _)| n >> i & 1 != 0).map(|(_, bit)| bit).sum())
}

fn accesses() -> impl Iterator<Item = Access> {
    let kinds = [Operation::Read, Operation::Write, Operation::Fetch];
    kinds.into_iter().flat_map(|kind| [By::User, By::Supervisor, By::Implicit].map(|by| Access { kind, by }))
}

/// Every setting of the registers that rights depend on.
fn registers(physical_bits: u8) -> impl Iterator<Item = Paging> {
    (0..1u32 << 6).map(move |n| Paging {
        cpu: Cpu { physical_bits, huge_pages: true },
        cr3: 0,
        la57: false,
        write_protect: n & 1 != 0,
        no_execute: n & 2 != 0,
        smep: n & 4 != 0,
        smap: n & 8 != 0,
        global_pages: n & 16 != 0,
        alignment_check: n & 32 != 0,
    })
}

#[test]
fn a_leaf_is_its_page_again() {
    for bits in all(&[1 << 12, 1 << 51, WRITABLE, USER, NO_EXECUTE, GLOBAL, DIRTY]) {
        for size in [Size::Small, Size::Large, Size::Huge] {
            let page = Leaf(bits).page(size);
            assert_eq!((page.frame, page.size), (bits & ADDRESS, size));
            assert_eq!(Leaf::new(page), Leaf(bits));
        }
    }
}

/// Every page, under every setting of the registers, for every access.
#[test]
fn what_a_cached_page_needs_is_what_usable_says() {
    for paging in registers(40) {
        for access in accesses() {
            let needs = Needs::of_a_page(&paging, access);
            for bits in all(&[1 << 12, WRITABLE, USER, NO_EXECUTE, GLOBAL, DIRTY]) {
                let page = Leaf(bits).page(Size::Small);
                assert_eq!(needs.met(Leaf(bits)), usable(&paging, page, access), "{page:?} {access:?} {paging:?}");
            }
        }
    }
}

/// Every entry of a last table, below every way there: what the walk's own functions make of it.
#[test]
fn what_an_entry_needs_is_what_the_walk_does() {
    let mut met = 0;
    for paging in registers(40) {
        for access in accesses() {
            let needs = Needs::of_an_entry(&paging, access);
            let bits = if access.kind == Operation::Write { ACCESSED | DIRTY } else { ACCESSED };
            // Two tables on the way, with each right or without.
            for way in all(&[1, 2, 4, 8, 16, 32]) {
                let some = |n: u64| [WRITABLE, USER, NO_EXECUTE].iter().enumerate().map(|(i, bit)| (n >> i & 1) * bit).sum::<u64>();
                let above = [way & 7, way >> 3].map(|n| some(n) | PRESENT | ACCESSED);
                let (mut at, mut rights) = (Cursor { table: 0x1000, level: 3, writable: true, user: true, no_execute: false }, Way::ROOT);
                for entry in above {
                    // An entry with XD may be a reserved one, and then no way leads through it.
                    if let Step::Table(next) = step(&paging, at, entry) {
                        (at, rights) = (next, rights.through(entry));
                    }
                }
                if at.level != 1 {
                    continue;
                }
                for entry in all(&[PRESENT, WRITABLE, USER, ACCESSED, DIRTY, PAT, GLOBAL, 1 << 45, NO_EXECUTE]) {
                    let expected = match step(&paging, at, entry) {
                        Step::Page(page) if entry & bits == bits && allows(&paging, page, access) => Some(page),
                        _ => None,
                    };
                    let with = rights.to(entry);
                    let page = needs.met(with).then(|| with.page_in(&paging, Size::Small));
                    assert_eq!(page, expected, "{entry:#x} under {at:?} for {access:?} with {paging:?}");
                    met += u32::from(page.is_some());
                }
            }
        }
    }
    assert!(met > 10_000, "{met}");
}
