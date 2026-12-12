//! A loom model of one frame-ring slot: the writer publishes frames 1 and 2 while the reader asks
//! for each. The steps are `simee_seqlock`'s own; only the data bytes are modeled, as relaxed
//! atomic words (loom can't model a racy memcpy). Property: a read the seqlock accepts holds one
//! whole frame. Run with `RUSTFLAGS="--cfg loom" cargo test -p simee-seqlock --release`; loom
//! prints the failing schedule's trace, and `LOOM_CHECKPOINT_FILE=<file> LOOM_CHECKPOINT_INTERVAL=1`
//! makes it replayable.
#![cfg(loom)]

use loom::sync::Arc;
use loom::sync::atomic::{AtomicU64, Ordering};
use loom::thread;
use simee_seqlock::{SeqWord, begin_write, end_write, fence_after_data, fence_before_data};

const WORDS: usize = 2;

struct Slot {
    seq: AtomicU64,
    frame: AtomicU64,
    data: [AtomicU64; WORDS],
}

/// The writer's view of `seq`: acquire loads and release stores, as `SharedMap::load_u64` and
/// `store_u64` do.
struct Word<'a>(&'a AtomicU64);

impl SeqWord for Word<'_> {
    fn load_acquire(&mut self) -> u64 {
        self.0.load(Ordering::Acquire)
    }
    fn store_release(&mut self, value: u64) {
        self.0.store(value, Ordering::Release);
    }
}

fn publish(s: &Slot, frame: u64) {
    let odd = begin_write(&mut Word(&s.seq));
    for w in &s.data {
        w.store(frame, Ordering::Relaxed);
    }
    s.frame.store(frame, Ordering::Relaxed);
    end_write(&mut Word(&s.seq), odd);
}

/// `Ring::read_into`'s order: header, barrier, data, barrier, sequence number again.
fn read(s: &Slot, want: u64) -> Option<[u64; WORDS]> {
    let seq0 = s.seq.load(Ordering::Relaxed);
    let frame = s.frame.load(Ordering::Relaxed);
    if seq0 % 2 == 1 || frame != want {
        return None;
    }
    fence_before_data();
    let data = [s.data[0].load(Ordering::Relaxed), s.data[1].load(Ordering::Relaxed)];
    fence_after_data();
    let seq1 = s.seq.load(Ordering::Relaxed);
    (seq0 == seq1).then_some(data)
}

#[test]
fn an_accepted_read_is_one_whole_frame() {
    let mut model = loom::model::Builder::new();
    model.preemption_bound = None;
    model.check(|| {
        let s = Arc::new(Slot { seq: AtomicU64::new(0), frame: AtomicU64::new(0), data: [AtomicU64::new(0), AtomicU64::new(0)] });
        let writer = {
            let s = s.clone();
            thread::spawn(move || {
                publish(&s, 1);
                publish(&s, 2);
            })
        };
        for want in [1, 2] {
            if let Some(data) = read(&s, want) {
                assert_eq!(data, [want; WORDS], "accepted a torn or rewritten frame");
            }
        }
        writer.join().unwrap();
    });
}
