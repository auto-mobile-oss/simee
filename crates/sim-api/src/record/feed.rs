//! `record_feed`'s sending side: lines one process hands to another process's recorder
//! (events, flows; design: "Ownership"). A call never waits for the owner: a line goes in a
//! bounded queue ([`FeedQueue`]) that a thread of its own empties, and a full queue drops its
//! oldest line and reports the drops with the next one, which the owner writes as `gap:<track>`.

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use sim_core::recording::feed::{Fed, FeedQueue};

/// Lines held per device and track before the oldest go.
pub(super) const QUEUE: usize = 1024;
/// How long the sender's thread waits for a line before it ends (the next line starts another).
const IDLE: Duration = Duration::from_secs(5);

/// What the owner is sent for one line: when it happened (the host's monotonic clock, comparable
/// across processes) and the line without its `t`, which the owner sets per recording.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Line {
    pub mono_ns: u64,
    pub body: serde_json::Value,
}

/// Sends one taken line; an error loses it (and is counted as a drop).
pub(super) type Send = dyn Fn(Fed<Line>) -> Result<(), String> + std::marker::Send + Sync;

/// The queue and thread for one device's one track.
pub(super) struct Feeder {
    state: Mutex<State>,
    wake: Condvar,
    send: Arc<Send>,
    idle: Duration,
}

struct State {
    queue: FeedQueue<Line>,
    running: bool,
}

impl Feeder {
    pub fn new(cap: usize, send: Arc<Send>) -> Arc<Feeder> {
        Arc::new(Feeder { state: Mutex::new(State { queue: FeedQueue::new(cap), running: false }), wake: Condvar::new(), send, idle: IDLE })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Queues `line`, never waiting for the owner; whether the queue was full (the oldest went).
    pub fn push(self: &Arc<Feeder>, line: Line) -> bool {
        let mut state = self.state();
        let dropped = state.queue.push(line);
        if !state.running {
            let me = self.clone();
            if std::thread::Builder::new().name("simee-record-feed".into()).spawn(move || me.run()).is_ok() {
                state.running = true;
            }
        }
        drop(state);
        self.wake.notify_one();
        dropped
    }

    /// Lines waiting.
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.state().queue.len()
    }

    fn run(self: Arc<Feeder>) {
        loop {
            let fed = {
                let mut state = self.state();
                loop {
                    if let Some(fed) = state.queue.pop() {
                        break fed;
                    }
                    let (next, timeout) = self.wake.wait_timeout(state, self.idle).unwrap_or_else(|p| p.into_inner());
                    state = next;
                    if timeout.timed_out() && state.queue.is_empty() {
                        state.running = false;
                        return;
                    }
                }
            };
            let carried = fed.dropped;
            if (self.send)(fed).is_err() {
                // The line is lost, and so are the drops it was to report.
                self.state().queue.lose(carried + 1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::sync::mpsc;

    use serde_json::json;

    use super::*;

    fn line(n: u64) -> Line {
        Line { mono_ns: n, body: json!({"n": n}) }
    }

    #[test]
    fn a_stuck_owner_drops_the_oldest_lines_and_the_next_one_sent_says_how_many() {
        let (sent_tx, sent_rx) = mpsc::channel();
        let (gate_tx, gate_rx) = mpsc::channel::<()>();
        let gate_rx = Mutex::new(gate_rx);
        let feeder = Feeder::new(
            4,
            Arc::new(move |fed: Fed<Line>| {
                // The first send waits for the test: the owner is slow.
                if fed.line.mono_ns == 0 {
                    gate_rx.lock().unwrap().recv().unwrap();
                }
                sent_tx.send((fed.line.mono_ns, fed.dropped)).unwrap();
                Ok(())
            }),
        );
        feeder.push(line(0));
        // Line 0 is in the sender's hands; ten more arrive behind it and only the newest four are kept.
        while feeder.len() > 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
        for n in 1..=10 {
            feeder.push(line(n));
        }
        gate_tx.send(()).unwrap();
        let got: Vec<(u64, u64)> = (0..5).map(|_| sent_rx.recv_timeout(Duration::from_secs(5)).unwrap()).collect();
        assert_eq!(got, [(0, 0), (7, 6), (8, 0), (9, 0), (10, 0)], "lines 1 to 6 were dropped, and line 7 reports six");
    }

    #[test]
    fn a_line_that_cannot_be_sent_is_counted_as_dropped() {
        let fail = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let (sent_tx, sent_rx) = mpsc::channel();
        let flag = fail.clone();
        let feeder = Feeder::new(
            8,
            Arc::new(move |fed: Fed<Line>| {
                if flag.load(std::sync::atomic::Ordering::SeqCst) {
                    return Err("owner gone".into());
                }
                sent_tx.send((fed.line.mono_ns, fed.dropped)).unwrap();
                Ok(())
            }),
        );
        feeder.push(line(1));
        while feeder.len() > 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(50));
        fail.store(false, std::sync::atomic::Ordering::SeqCst);
        feeder.push(line(2));
        assert_eq!(sent_rx.recv_timeout(Duration::from_secs(5)).unwrap(), (2, 1));
    }
}
