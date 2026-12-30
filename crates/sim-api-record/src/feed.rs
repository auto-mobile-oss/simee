//! `record_feed`'s sending side: lines one process hands to another process's recorder
//! (events, flows; design: "Ownership"). A call never waits for the owner: a line goes in a
//! bounded queue ([`FeedQueue`]) that a thread of its own empties, and a full queue drops its
//! oldest line and reports the drops with the next one, which the owner writes as `gap:<track>`.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use sim_recording::recording::feed::{Fed, FeedQueue};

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
    /// Notified when a send ends.
    sent: Condvar,
    send: Arc<Send>,
    idle: Duration,
}

struct State {
    queue: FeedQueue<Line>,
    running: bool,
    /// A line taken and not yet sent.
    sending: bool,
    /// The drops the line being sent carries to the owner.
    carrying: u64,
    /// Lines ever pushed: a line's position in the queue's history, which [`Feeder::mark`] reads.
    pushed: u64,
    /// Calls in [`Feeder::drain`] now, and the most there have been at once.
    #[cfg(test)]
    draining: (u32, u32),
}

impl Feeder {
    pub fn new(cap: usize, send: Arc<Send>) -> Arc<Feeder> {
        Arc::new(Feeder {
            state: Mutex::new(State {
                queue: FeedQueue::new(cap),
                running: false,
                sending: false,
                carrying: 0,
                pushed: 0,
                #[cfg(test)]
                draining: (0, 0),
            }),
            wake: Condvar::new(),
            sent: Condvar::new(),
            send,
            idle: IDLE,
        })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Queues `line`, never waiting for the owner; whether the queue was full (the oldest went).
    pub fn push(self: &Arc<Feeder>, line: Line) -> bool {
        let mut state = self.state();
        let dropped = state.queue.push(line);
        state.pushed += 1;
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

    /// The position after the newest line pushed: what [`Feeder::drain`] waits for.
    pub fn mark(&self) -> u64 {
        self.state().pushed
    }

    /// Waits until every line pushed before `mark` has been sent (or lost), or `deadline` passes;
    /// returns at once when they have. How many lines were lost to the caller: those still unsent
    /// (the line in flight at the deadline too) and the drops and failed sends no line has
    /// reported yet, which no later line will report to a take that is stopping. Unsent lines
    /// stay queued, so lines pushed after `mark`, which other recordings of the device want, are
    /// never discarded.
    pub fn drain(&self, mark: u64, deadline: Instant) -> u64 {
        #[cfg(test)]
        {
            let mut state = self.state();
            state.draining.0 += 1;
            state.draining.1 = state.draining.1.max(state.draining.0);
        }
        let lost = self.wait_sent(mark, deadline);
        #[cfg(test)]
        {
            self.state().draining.0 -= 1;
        }
        lost
    }

    fn wait_sent(&self, mark: u64, deadline: Instant) -> u64 {
        let mut state = self.state();
        loop {
            // The oldest line not yet settled: in flight, else at the queue's front.
            let in_flight = u64::from(state.sending);
            let oldest = state.pushed - state.queue.len() as u64 - in_flight;
            let unreported = state.queue.unreported();
            if oldest >= mark {
                return unreported;
            }
            let Some(left) = deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) else {
                return mark - oldest + unreported + state.carrying;
            };
            state = self.sent.wait_timeout(state, left).unwrap_or_else(|p| p.into_inner()).0;
        }
    }

    /// The most [`Feeder::drain`] calls there have been at once.
    #[cfg(test)]
    pub fn peak_drains(&self) -> u32 {
        self.state().draining.1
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
                        state.sending = true;
                        state.carrying = fed.dropped;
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
            let failed = (self.send)(fed).is_err();
            let mut state = self.state();
            if failed {
                // The line is lost, and so are the drops it was to report.
                state.queue.lose(carried + 1);
            }
            state.sending = false;
            state.carrying = 0;
            drop(state);
            self.sent.notify_all();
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
    fn draining_waits_for_the_queue_and_the_line_in_flight_and_counts_what_the_deadline_cuts_off() {
        let (gate_tx, gate_rx) = mpsc::channel::<()>();
        let gate_rx = Mutex::new(gate_rx);
        let sent = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let count = sent.clone();
        let feeder = Feeder::new(
            8,
            Arc::new(move |_: Fed<Line>| {
                gate_rx.lock().unwrap().recv().unwrap();
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            }),
        );
        for n in 0..3 {
            feeder.push(line(n));
        }
        for _ in 0..3 {
            gate_tx.send(()).unwrap();
        }
        assert_eq!(feeder.drain(feeder.mark(), Instant::now() + Duration::from_secs(10)), 0);
        assert_eq!(sent.load(std::sync::atomic::Ordering::SeqCst), 3, "all three were sent before drain returned");
        // Nothing opens the gate now: the deadline passes with one line in flight and one queued.
        feeder.push(line(3));
        feeder.push(line(4));
        assert_eq!(
            feeder.drain(feeder.mark(), Instant::now() + Duration::from_millis(50)),
            2,
            "the queued line and the one in flight are both counted"
        );
        assert_eq!(feeder.len(), 1, "and it stays queued: it isn't discarded");
        gate_tx.send(()).unwrap();
    }

    #[test]
    fn draining_stops_at_the_position_seen_and_returns_once_those_lines_are_sent() {
        let (sent_tx, sent_rx) = mpsc::channel();
        let (gate_tx, gate_rx) = mpsc::channel::<()>();
        let gate_rx = Mutex::new(gate_rx);
        let feeder = Feeder::new(
            16,
            Arc::new(move |fed: Fed<Line>| {
                gate_rx.lock().unwrap().recv().unwrap();
                sent_tx.send(fed.line.mono_ns).unwrap();
                Ok(())
            }),
        );
        for n in 0..2 {
            feeder.push(line(n));
        }
        let mark = feeder.mark();
        // Traffic for another take keeps arriving behind the mark, and the owner is slow for it.
        for n in 2..6 {
            feeder.push(line(n));
        }
        gate_tx.send(()).unwrap();
        gate_tx.send(()).unwrap();
        let started = Instant::now();
        assert_eq!(feeder.drain(mark, Instant::now() + Duration::from_secs(30)), 0);
        assert!(started.elapsed() < Duration::from_secs(20), "it didn't wait for the lines behind the mark");
        assert_eq!(sent_rx.try_iter().collect::<Vec<_>>(), [0, 1]);
        // The later lines are still there for whoever they were meant for.
        for _ in 0..4 {
            gate_tx.send(()).unwrap();
        }
        let rest: Vec<u64> = (0..4).map(|_| sent_rx.recv_timeout(Duration::from_secs(5)).unwrap()).collect();
        assert_eq!(rest, [2, 3, 4, 5]);
    }

    #[test]
    fn a_line_pushed_behind_a_stuck_one_is_counted_only_up_to_the_mark() {
        let (gate_tx, gate_rx) = mpsc::channel::<()>();
        let gate_rx = Mutex::new(gate_rx);
        let feeder = Feeder::new(
            16,
            Arc::new(move |_: Fed<Line>| {
                gate_rx.lock().unwrap().recv().unwrap();
                Ok(())
            }),
        );
        for n in 0..3 {
            feeder.push(line(n));
        }
        let mark = feeder.mark();
        feeder.push(line(3));
        assert_eq!(feeder.drain(mark, Instant::now() + Duration::from_millis(50)), 3, "lines 0 (in flight), 1 and 2; 3 is behind the mark");
        for _ in 0..4 {
            gate_tx.send(()).unwrap();
        }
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

    fn gated(cap: usize) -> (Arc<Feeder>, mpsc::Sender<()>) {
        let (gate_tx, gate_rx) = mpsc::channel::<()>();
        let gate_rx = Mutex::new(gate_rx);
        let feeder = Feeder::new(
            cap,
            Arc::new(move |_: Fed<Line>| {
                gate_rx.lock().unwrap().recv().unwrap();
                Ok(())
            }),
        );
        (feeder, gate_tx)
    }

    #[test]
    fn queue_drops_no_later_line_will_report_are_counted_at_the_drain() {
        let (feeder, gate) = gated(1);
        feeder.push(line(0));
        while feeder.len() > 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
        // Line 0 is in flight; 1 and 2 are dropped for 3.
        for n in 1..=3 {
            feeder.push(line(n));
        }
        assert_eq!(
            feeder.drain(feeder.mark(), Instant::now() + Duration::from_millis(50)),
            4,
            "the line in flight, the queued one and the two drops"
        );
        for _ in 0..2 {
            gate.send(()).unwrap();
        }
    }

    #[test]
    fn a_failed_send_is_counted_at_the_drain_though_no_line_follows_to_report_it() {
        let feeder = Feeder::new(8, Arc::new(|_: Fed<Line>| Err("owner gone".into())));
        feeder.push(line(1));
        feeder.push(line(2));
        assert_eq!(feeder.drain(feeder.mark(), Instant::now() + Duration::from_secs(10)), 2);
    }

    #[test]
    fn the_drops_a_line_in_flight_carries_are_counted_when_the_deadline_cuts_it_off() {
        let (feeder, gate) = gated(1);
        feeder.push(line(0));
        while feeder.len() > 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
        for n in 1..=3 {
            feeder.push(line(n));
        }
        // Line 0 finishes and line 3 is taken, carrying the two drops, and then waits at the gate.
        gate.send(()).unwrap();
        while feeder.len() > 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(feeder.drain(feeder.mark(), Instant::now() + Duration::from_millis(50)), 3);
        gate.send(()).unwrap();
    }
}
