//! The process's trace once enabled: the global `mark` reaches the ring through the injected clock.

use simee_emu_proto::frame_trace::{self, Stage};
use std::sync::atomic::{AtomicU64, Ordering};

static NOW: AtomicU64 = AtomicU64::new(1000);

#[test]
fn enabling_turns_the_global_mark_on() {
    frame_trace::mark(1, Stage::Post);
    assert!(!frame_trace::enabled(), "marks before enabling record nothing");
    let t = frame_trace::enable(|| NOW.fetch_add(10, Ordering::Relaxed));
    assert!(frame_trace::enabled());
    frame_trace::mark(1, Stage::Post);
    frame_trace::mark(1, Stage::Sent);
    let r = t.snapshot();
    assert_eq!(r.len(), 1);
    assert_eq!((r[0].at[Stage::Post as usize], r[0].at[Stage::Sent as usize]), (1000, 1010));
    // A second enable keeps the first clock and ring.
    let again = frame_trace::enable(|| 0);
    assert!(std::ptr::eq(t, again));
}

#[test]
fn the_ring_is_kept_in_a_file() {
    let dir = std::env::temp_dir().join(format!("simee-ft-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let path = dir.join(frame_trace::file_for("t", "test", 1));
    let t: &'static frame_trace::FrameTrace = Box::leak(Box::new(frame_trace::FrameTrace::new(|| 5)));
    t.mark(9, Stage::Post);
    frame_trace::keep_written(t, "test", 1, path.to_string_lossy().into_owned(), std::time::Duration::from_millis(10));
    let start = std::time::Instant::now();
    let text = loop {
        if let Ok(text) = std::fs::read_to_string(&path) {
            break text;
        }
        assert!(start.elapsed() < std::time::Duration::from_secs(10), "no file");
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    let trace = frame_trace::parse(&text).expect("a trace");
    assert_eq!((trace.process.as_str(), trace.records.len(), trace.records[0].frame), ("test", 1, 9));
    std::fs::remove_dir_all(&dir).ok();
}
