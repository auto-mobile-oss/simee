//! Every schedule of one vCPU that changes a page table and shoots the old translation down, and
//! one that keeps using it, goes away and comes back (`RUSTFLAGS="--cfg loom" cargo test`,
//! scripts/check-loom.sh). Once the asker's wait has ended it reuses the page, so no later access of
//! the other may go by the old translation.
#![cfg(loom)]

use loom::sync::Arc;
use loom::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use loom::thread;
use simee_emu_shootdown::Shootdown;

const OLD: u32 = 1;
const NEW: u32 = 2;

struct Machine {
    shootdown: Shootdown<bool>,
    /// The page table entry.
    table: AtomicU32,
    /// The old page has another use.
    reused: AtomicBool,
}

/// One instruction's access through the TLB.
fn access(machine: &Machine, tlb: &mut Option<u32>) {
    let page = *tlb.get_or_insert_with(|| machine.table.load(Ordering::Relaxed));
    assert!(page != OLD || !machine.reused.load(Ordering::Relaxed), "an access of a page that has another use");
}

#[test]
fn no_access_goes_by_a_translation_shot_down() {
    loom::model(|| {
        let machine = Arc::new(Machine { shootdown: Shootdown::new(2), table: AtomicU32::new(OLD), reused: AtomicBool::new(false) });
        let target = {
            let machine = machine.clone();
            thread::spawn(move || {
                let mut tlb = None;
                // It runs, waits for an interrupt, and runs again.
                for _ in 0..2 {
                    machine.shootdown.enter(1);
                    machine.shootdown.serve(1, |_| tlb = None);
                    access(&machine, &mut tlb);
                    machine.shootdown.leave(1);
                }
            })
        };
        machine.table.store(NEW, Ordering::Relaxed);
        let asked = machine.shootdown.post(1, |all| *all = true);
        while !machine.shootdown.complete(1, asked) {
            thread::yield_now();
        }
        machine.reused.store(true, Ordering::Relaxed);
        target.join().expect("the other vCPU");
    });
}
