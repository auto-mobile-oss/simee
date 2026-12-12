//! The display store's frame trace stages (its own process: the trace is the process's).

use emu_proto::frame_trace::{self, Stage};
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

/// A reader that sees frame `n` counted finds its `post` stamp: the stamp comes before the frame
/// is visible, so a stream thread's later stamps are never ahead of it.
#[test]
fn a_counted_frame_already_has_its_post_stamp() {
    let trace = frame_trace::enable(|| NOW.fetch_add(1, Ordering::Relaxed));
    let store = std::sync::Arc::new(FrameStore::default());
    let writer = {
        let store = store.clone();
        std::thread::spawn(move || {
            for _ in 0..3000 {
                store.present(1, 1, 4, 67, &[1, 2, 3, 4]);
            }
        })
    };
    while !writer.is_finished() {
        let n = store.frames();
        if n == 0 {
            continue;
        }
        let r = trace.snapshot().into_iter().find(|r| r.frame == n);
        // Evicted by a newer frame already is fine; a present frame without its post is not.
        if let Some(r) = r {
            assert!(r.at[Stage::Post as usize] != 0, "frame {n} was counted before its post stamp: {r:?}");
        }
    }
    writer.join().expect("writer");
    // The writer can finish before this thread reads once (a slow, instrumented build): the last
    // frame counted is still checked, so every run checks at least one frame.
    let n = store.frames();
    let r = trace.snapshot().into_iter().find(|r| r.frame == n).expect("the last frame is traced");
    assert!(r.at[Stage::Post as usize] != 0, "frame {n} has no post stamp: {r:?}");
}
