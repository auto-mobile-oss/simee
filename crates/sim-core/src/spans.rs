//! Where a call's time goes: named spans on one timeline, taken only while someone asks ([`record`]).
//!
//! A step worth naming is wrapped in [`span`]. With no recording on this thread that is one look at a thread-local
//! value and the step itself, so a span may stay in code that ships. A process a call starts writes its own spans to a
//! file, on the same clock, and [`add`] puts them beside the call's ([`parse`] reads them).

use std::cell::{Cell, RefCell};

use serde::{Deserialize, Serialize};

/// The clocks of a recording, in nanoseconds: the host's monotonic one, which another process can stamp with too, and
/// the time this thread has run.
#[derive(Clone, Copy, Debug)]
pub struct Clocks {
    pub wall: fn() -> u64,
    pub cpu: fn() -> u64,
}

/// One step of a call. Steps nest by their times: one is inside another of its thread that began before and ended after.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    pub name: String,
    pub start_ns: u64,
    pub end_ns: u64,
    /// How long its thread ran in it: less than the time that passed while it waited.
    pub cpu_ns: u64,
    /// How long all threads of its process ran in it, where the process said so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_cpu_ns: Option<u64>,
    /// The thread it ran on, by a number of the process's own; 0 is the thread the call runs on.
    #[serde(default)]
    pub thread: u64,
    /// The process it ran in: empty for the one that answers the call.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub process: String,
}

thread_local! {
    static ON: Cell<bool> = const { Cell::new(false) };
    static TAKEN: RefCell<Option<(Clocks, Vec<Span>)>> = const { RefCell::new(None) };
}

/// Whether this thread's spans are being recorded.
pub fn on() -> bool {
    ON.get()
}

/// Runs `step`, as the span `name` while a recording is on.
pub fn span<T>(name: &str, step: impl FnOnce() -> T) -> T {
    if !on() {
        return step();
    }
    let Some(clocks) = TAKEN.with_borrow(|t| t.as_ref().map(|t| t.0)) else { return step() };
    let (start_ns, cpu) = ((clocks.wall)(), (clocks.cpu)());
    let made = step();
    let cpu_ns = (clocks.cpu)().saturating_sub(cpu);
    add([Span {
        name: name.to_owned(),
        start_ns,
        end_ns: (clocks.wall)(),
        cpu_ns,
        process_cpu_ns: None,
        thread: 0,
        process: String::new(),
    }]);
    made
}

/// Adds spans taken elsewhere, on the same clock, to this thread's recording.
pub fn add(spans: impl IntoIterator<Item = Span>) {
    TAKEN.with_borrow_mut(|t| {
        if let Some((_, taken)) = t {
            taken.extend(spans);
        }
    });
}

/// Runs `call` with this thread's spans recorded: what it answered, and the spans in the order they began. A recording
/// inside another is part of the outer one, and answers none.
pub fn record<T>(clocks: Clocks, call: impl FnOnce() -> T) -> (T, Vec<Span>) {
    /// Off again though the call panics: a server's thread goes on to the next.
    struct Off;
    impl Drop for Off {
        fn drop(&mut self) {
            ON.set(false);
        }
    }
    if on() {
        return (call(), Vec::new());
    }
    TAKEN.set(Some((clocks, Vec::new())));
    ON.set(true);
    let off = Off;
    let answer = call();
    drop(off);
    let mut spans = TAKEN.take().map(|t| t.1).unwrap_or_default();
    // The longer first where two begin together: it holds the other.
    spans.sort_by_key(|s| (s.start_ns, std::cmp::Reverse(s.end_ns)));
    (answer, spans)
}

/// The spans a process wrote, one JSON object a line, as `process`'s. A line that is none is passed over: a kill can
/// tear the last one.
pub fn parse(lines: &str, process: &str) -> Vec<Span> {
    let own = |s: Span| Span { process: process.to_owned(), ..s };
    lines.lines().filter_map(|l| serde_json::from_str(l).ok()).map(own).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local!(static NOW: Cell<u64> = const { Cell::new(0) });

    /// A clock that moves by 10 at each look.
    fn tick() -> u64 {
        NOW.set(NOW.get() + 10);
        NOW.get()
    }

    const CLOCKS: Clocks = Clocks { wall: tick, cpu: || 0 };

    #[test]
    fn nothing_is_taken_unless_someone_asks() {
        assert_eq!(span("a", || 7), 7);
        assert_eq!(NOW.get(), 0, "no clock was read");
        add([Span { name: "lost".into(), start_ns: 1, end_ns: 2, cpu_ns: 0, process_cpu_ns: None, thread: 0, process: String::new() }]);
        assert!(record(CLOCKS, || ()).1.is_empty());
    }

    #[test]
    fn spans_come_in_the_order_they_began_the_outer_first() {
        let (answer, spans) = record(CLOCKS, || span("outer", || span("inner", || 1) + span("next", || 2)));
        assert_eq!(answer, 3);
        assert_eq!(spans.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["outer", "inner", "next"]);
        assert!(spans[0].start_ns < spans[1].start_ns && spans[2].end_ns < spans[0].end_ns);
        assert!(!on());
    }

    #[test]
    fn a_recording_inside_another_belongs_to_it() {
        let (inner, spans) = record(CLOCKS, || record(CLOCKS, || span("a", || ())).1);
        assert!(inner.is_empty() && spans.len() == 1);
    }

    #[test]
    fn a_call_that_panics_ends_its_recording() {
        assert!(std::panic::catch_unwind(|| record(CLOCKS, || panic!("as a method might"))).is_err());
        assert!(!on());
        assert!(record(CLOCKS, || ()).1.is_empty(), "nothing is left of it");
    }

    #[test]
    fn another_processes_spans_keep_their_times_and_take_its_name() {
        let line = r#"{"name":"bind","start_ns":5,"end_ns":9,"cpu_ns":3,"thread":2,"process_cpu_ns":8}"#;
        let read = parse(&format!("{line}\n{{\"name\":\"torn"), "app");
        let bind =
            Span { name: "bind".into(), start_ns: 5, end_ns: 9, cpu_ns: 3, process_cpu_ns: Some(8), thread: 2, process: "app".into() };
        assert_eq!(read, std::slice::from_ref(&bind));
        assert_eq!(record(CLOCKS, || add(read)).1, [bind]);
    }
}
