//! The Actions panel (#3849): a ring of every action the window dispatched (`Action`, the queue
//! `poll` drains), with when it ran, how long it took and whether it changed anything the State
//! panel shows, and Pause and Step over that queue. The rules are `sim_core::devtools_actions`;
//! this is the hook in `poll`'s loop ([`take`], [`before`], [`after`]) and the view.
//!
//! - **Always on, small**: the ring keeps each action's name, summary and duration from launch,
//!   host open or not. Whether it changed anything is measured only while the host is open (a
//!   digest of the State tree before and after), so a closed host costs one `Debug` text and two
//!   clock reads per action.
//! - **Pause** holds what is queued. **Step** runs the oldest held action and no more; **Resume**
//!   runs the rest in order. Closing the host resumes. At most 500 are held: a queue that refills while paused drops the newest past that and counts them (`overflowed`).
//! - The host's own buttons are not `Action`s, so they never enter the ring.

#[cfg(not(test))]
use std::sync::OnceLock;
use std::sync::atomic::Ordering;
use std::sync::{Mutex, MutexGuard};
use std::time::Instant;

use rune::tok::{Theme, type_};
use rune::{El, ScrollSpec, col, row, text};
use serde_json::Value;
use sim_core::devtools_actions::{self, ActionEntry, ActionLog, Gate};

use super::{OPEN, chip, lock, now_ms};
use crate::{Action, State};

/// The Actions panel's state in the window: the gate over the queue.
#[derive(Default)]
pub struct Ui {
    pub gate: Gate<Action>,
    /// The State tree's digest as the last poll saw it, to tell when it changed.
    pub tree_digest: Option<u64>,
}

#[cfg(not(test))]
static LOG: OnceLock<Mutex<ActionLog>> = OnceLock::new();

/// The process's action ring.
#[cfg(not(test))]
pub fn log() -> MutexGuard<'static, ActionLog> {
    lock(LOG.get_or_init(|| Mutex::new(ActionLog::default())))
}

/// Under test, one ring per thread: `cargo test` runs every test in one process, and any test's
/// `poll` records its actions, so a shared ring would hold other tests' actions. (Each thread's
/// ring is leaked, a few KB per test thread.)
#[cfg(test)]
pub fn log() -> MutexGuard<'static, ActionLog> {
    thread_local! {
        static LOG: &'static Mutex<ActionLog> = Box::leak(Box::new(Mutex::new(ActionLog::default())));
    }
    lock(LOG.with(|l| *l))
}

/// The Actions panel's snapshot: the ring and the gate.
pub fn snapshot(_: &State) -> Value {
    log().snapshot(devtools_actions::MAX_ENTRIES)
}

/// Tells the ring what the gate holds, and the publisher to write it.
fn sync_gate(s: &State) {
    let held: Vec<String> = s.devtools.actions.gate.held().map(|a| format!("{a:?}")).collect();
    log().set_gate(s.devtools.actions.gate.is_paused(), &held, s.devtools.actions.gate.overflowed());
    super::publisher::dirty();
}

/// What `poll` runs now: the queued actions, each with whether Step let it out. Not paused, all
/// of them in order; paused, the held ones wait and only a stepped one goes.
pub fn take(s: &mut State) -> Vec<(Action, bool)> {
    let queued = std::mem::take(&mut s.actions);
    let gate = &mut s.devtools.actions.gate;
    let gated = gate.is_paused() || gate.held_len() > 0;
    let out = gate.admit(queued);
    if gated {
        sync_gate(s);
    }
    out
}

/// What [`before`] saw, for [`after`].
pub struct Probe {
    debug: String,
    started: Instant,
    at_ms: u64,
    tree: Option<u64>,
    stepped: bool,
}

/// Starts timing an action; while the host is open, digests the State tree first.
pub fn before(s: &State, action: &Action, stepped: bool) -> Probe {
    let tree = OPEN.load(Ordering::Relaxed).then(|| devtools_actions::digest(&super::state::tree(s)));
    Probe { debug: format!("{action:?}"), started: Instant::now(), at_ms: now_ms(), tree, stepped }
}

/// Ends the timing and records the action: its duration, and whether the State tree differs.
pub fn after(s: &State, probe: Probe) {
    let duration_us = u64::try_from(probe.started.elapsed().as_micros()).unwrap_or(u64::MAX);
    let changed = probe.tree.map(|before| before != devtools_actions::digest(&super::state::tree(s)));
    log().record(probe.at_ms, &probe.debug, duration_us, changed, probe.stepped);
    super::publisher::dirty();
    super::wake();
}

// ----- the view ---------------------------------------------------------------------------------

/// The newest actions drawn.
const ROWS: usize = 200;

fn pause_or_resume(s: &mut State) {
    let gate = &mut s.devtools.actions.gate;
    if gate.is_paused() {
        gate.resume()
    } else {
        gate.pause()
    }
    sync_gate(s);
}

fn step(s: &mut State) {
    s.devtools.actions.gate.step();
    sync_gate(s);
}

fn clear(s: &mut State) {
    let held: Vec<String> = s.devtools.actions.gate.held().map(|a| format!("{a:?}")).collect();
    let paused = s.devtools.actions.gate.is_paused();
    let mut log = log();
    *log = ActionLog::default();
    log.set_gate(paused, &held, s.devtools.actions.gate.overflowed());
    drop(log);
    super::publisher::dirty();
}

/// Closing the host runs what a pause held.
pub fn release(s: &mut State) {
    s.devtools.actions.gate.resume();
    sync_gate(s);
}

fn clock(ms: u64) -> String {
    let secs = ms / 1000;
    format!("{:02}:{:02}:{:02}.{:03}", secs / 3600 % 24, secs / 60 % 60, secs % 60, ms % 1000)
}

fn duration(us: u64) -> String {
    if us >= 1_000_000 {
        format!("{:.2} s", us as f64 / 1e6)
    } else if us >= 1_000 {
        format!("{:.1} ms", us as f64 / 1e3)
    } else {
        format!("{us} µs")
    }
}

fn flag(e: &ActionEntry) -> (&'static str, &'static str) {
    match e.changed {
        Some(true) => ("changed", "changed something visible"),
        Some(false) => ("no change", "changed nothing visible"),
        None => ("–", "not measured: the host was closed"),
    }
}

fn entry_row(e: &ActionEntry, t: Theme) -> El {
    let (flag_text, flag_help) = flag(e);
    let flag_color = match e.changed {
        Some(false) => rune::tok::accent(3, true),
        _ => t.text_secondary,
    };
    row()
        .key(format!("devtools-action-{}", e.seq))
        .role("row")
        .label(format!(
            "{} {} {} {}{}",
            clock(e.at_ms),
            e.name,
            duration(e.duration_us),
            flag_help,
            if e.stepped { ", stepped" } else { "" }
        ))
        .w_full()
        .gap(8.0)
        .child(text(clock(e.at_ms)).font(type_::MONO_CAPTION).color(t.text_secondary))
        .child(text(duration(e.duration_us)).font(type_::MONO_CAPTION).color(t.text_secondary).w(64.0))
        .child(text(flag_text).font(type_::MONO_CAPTION).color(flag_color).w(64.0))
        .child(text(e.summary.clone()).font(type_::MONO_CAPTION).color(t.text).truncate().grow(1.0).min_w(0.0))
}

pub fn view(s: &State, t: Theme) -> El {
    let gate = &s.devtools.actions.gate;
    let (shown, total, dropped) = {
        let l = log();
        let v: Vec<ActionEntry> = l.iter().rev().take(ROWS).cloned().collect();
        (v, l.len(), l.dropped())
    };
    let held: Vec<String> = gate.held().map(|a| format!("{a:?}")).collect();
    let bar = row()
        .key("devtools-actions-bar")
        .w_full()
        .px(8.0)
        .py(4.0)
        .gap(6.0)
        .center_y()
        .child(
            text(format!(
                "{total} actions{}{}{}",
                if dropped > 0 { format!(" ({dropped} older dropped)") } else { String::new() },
                if gate.is_paused() { format!(", paused with {} held", held.len()) } else { String::new() },
                if gate.overflowed() > 0 { format!(" ({} past the bound dropped)", gate.overflowed()) } else { String::new() },
            ))
            .key("devtools-actions-status")
            .font(type_::LABEL)
            .color(t.text_secondary)
            .grow(1.0),
        )
        .child(chip(
            "devtools-actions-pause",
            if gate.is_paused() { "Resume" } else { "Pause" },
            if gate.is_paused() { "Run the held actions and follow new ones" } else { "Hold queued actions before they run" },
            Some(gate.is_paused()),
            t,
            pause_or_resume,
        ))
        .child(chip("devtools-actions-step", "Step", "Run the oldest held action, and only that one", None, t, step))
        .child(chip("devtools-actions-clear", "Clear", "Empty the ring (held actions stay held)", None, t, clear));
    let mut list = col().key("devtools-actions").w_full().gap(1.0).px(8.0);
    // Newest last, as the Console lists, so the view sticks to the bottom.
    for e in shown.iter().rev() {
        list = list.child(entry_row(e, t));
    }
    if shown.is_empty() {
        list = list.child(text("No action has run yet").key("devtools-actions-empty").font(type_::BODY).color(t.text_secondary));
    }
    let mut out = col().key("devtools-actions-panel").w_full().gap(4.0).child(bar);
    if !held.is_empty() {
        let mut queue = col()
            .key("devtools-actions-held")
            .w_full()
            .px(8.0)
            .gap(1.0)
            .child(text(format!("Held, oldest first ({})", held.len())).font(type_::LABEL).color(rune::tok::accent(3, true)));
        for (i, h) in held.iter().take(20).enumerate() {
            queue = queue.child(
                text(format!("{}. {}", i + 1, devtools_actions::summarize(h)))
                    .key(format!("devtools-held-{i}"))
                    .font(type_::MONO_CAPTION)
                    .color(t.text)
                    .truncate(),
            );
        }
        out = out.child(queue);
    }
    out.child(list.scroll(ScrollSpec { stick_bottom: true }).w_full().grow(1.0).min_h(0.0))
}
