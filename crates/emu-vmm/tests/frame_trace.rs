//! The display store's frame trace stages (its own process: the trace is the process's).

use sim_core::frame_trace::{self, Stage};
use simee_emu_vmm::display::{DisplaySink, FrameStore};
use std::sync::atomic::{AtomicU64, Ordering};

static NOW: AtomicU64 = AtomicU64::new(1);

#[test]
fn a_frame_is_stamped_posted_then_read() {
    let trace = frame_trace::enable(|| NOW.fetch_add(1, Ordering::Relaxed));
    let store = FrameStore::default();
    store.set_readback(Box::new(|_, _, buf| {
        buf.fill(7);
        true
    }));
    store.posted(2, 1);
    assert_eq!(store.latest(|c| c.frame), Some(1));
    let r = trace.snapshot().into_iter().find(|r| r.frame == 1).expect("frame 1 traced");
    let at = |s: Stage| r.at[s as usize];
    assert!(at(Stage::Post) != 0 && at(Stage::Post) < at(Stage::ReadStart) && at(Stage::ReadStart) < at(Stage::ReadEnd), "{r:?}");
    // A second reader of the same frame reads nothing: the stamps stay.
    let before = at(Stage::ReadEnd);
    assert_eq!(store.latest(|c| c.frame), Some(1));
    let r = trace.snapshot().into_iter().find(|r| r.frame == 1).expect("frame 1 traced");
    assert_eq!(r.at[Stage::ReadEnd as usize], before);
    // A presented frame is stamped too.
    store.present(1, 1, 4, 67, &[1, 2, 3, 4]);
    assert!(trace.snapshot().iter().any(|r| r.frame == 2 && r.at[Stage::Post as usize] != 0));
}
