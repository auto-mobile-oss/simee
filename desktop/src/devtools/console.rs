//! The Console panel (#3862): simee's own log, from the ring (`sim_core::devtools`), with level
//! chips, a target filter, a find box that is plain text or a regex, pause and clear, and a line
//! for the closed command language (`help` lists it). Nothing it takes is evaluated: a command
//! changes the filter or asks for text.

use rune::tok::{Theme, radius, type_};
use rune::{Align, El, Key, KeyEvent, LiveRegion, ScrollSpec, TextEdit, Tx, col, row, text};
use serde_json::Value;
use sim_core::devtools::{Console, Event, Level, Outcome, Ring};

use super::{chip, ring};
use crate::State;

/// The events drawn at most: the newest of what shows.
const ROWS: usize = 300;

/// The Console's state in the window: the view over the ring, and what its boxes hold.
#[derive(Default)]
pub struct Ui {
    pub console: Console,
    pub find: TextEdit,
    pub target: TextEdit,
    pub command: TextEdit,
    /// What the last command said, and whether it failed.
    pub reply: Option<(String, bool)>,
}

/// The Console's snapshot as the window shows it: its filter and pause applied.
pub fn snapshot(s: &State) -> Value {
    s.devtools.console.console.snapshot(&ring(), 200)
}

/// Runs a command line against the ring: its answer is the reply line. An export's text comes
/// back, for the clipboard.
pub fn apply(ui: &mut Ui, line: &str, ring: &Ring) -> Option<String> {
    let mut copy = None;
    ui.reply = Some(match ui.console.run(line, ring) {
        Ok(Outcome::Done(msg)) => (msg, false),
        Ok(Outcome::Text(json_lines)) => {
            let reply = format!("copied {} events as JSON lines", json_lines.lines().count());
            copy = Some(json_lines);
            (reply, false)
        }
        Err(e) => (e, true),
    });
    // The boxes follow what the commands set.
    let f = &ui.console.filter;
    ui.find = TextEdit::new(f.find());
    ui.target = TextEdit::new(&f.target);
    copy
}

/// The find and target boxes were edited: the filter follows.
fn edited(s: &mut State, _: &mut Tx) {
    let ui = &mut s.devtools.console;
    let f = &mut ui.console.filter;
    f.target = ui.target.text.clone();
    let (regex, case) = (f.is_regex(), f.is_case_sensitive());
    f.set_find(&ui.find.text, regex, case);
}

fn set_regex(s: &mut State) {
    let f = &mut s.devtools.console.console.filter;
    let (find, regex, case) = (f.find().to_owned(), !f.is_regex(), f.is_case_sensitive());
    f.set_find(&find, regex, case);
}

fn set_case(s: &mut State) {
    let f = &mut s.devtools.console.console.filter;
    let (find, regex, case) = (f.find().to_owned(), f.is_regex(), !f.is_case_sensitive());
    f.set_find(&find, regex, case);
}

fn flip_level(s: &mut State, level: Level) {
    let f = &mut s.devtools.console.console.filter;
    let on = f.shows_level(level);
    f.set_level(level, !on);
}

fn pause_or_resume(s: &mut State) {
    let r = ring().clone();
    let c = &mut s.devtools.console.console;
    if c.is_paused() { c.resume() } else { c.pause(&r) }
}

fn clear(s: &mut State) {
    let r = ring().clone();
    s.devtools.console.console.clear(&r);
}

/// Return in the command line runs it.
fn command_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    if k.key != Key::Enter {
        return false;
    }
    let line = std::mem::take(&mut s.devtools.console.command).text.clone();
    let r = ring().clone();
    if let Some(text) = apply(&mut s.devtools.console, &line, &r) {
        tx.copy(text);
    }
    tx.request_poll();
    true
}

fn level_color(level: Level, t: Theme) -> rune::Color {
    match level {
        Level::Error => rune::tok::accent(2, true),
        Level::Warn => rune::tok::accent(3, true),
        Level::Info => t.text,
        Level::Debug | Level::Trace => t.text_secondary,
    }
}

fn clock(ms: u64) -> String {
    let secs = ms / 1000;
    format!("{:02}:{:02}:{:02}.{:03}", secs / 3600 % 24, secs / 60 % 60, secs % 60, ms % 1000)
}

fn event_row(e: &Event, t: Theme) -> El {
    let line = e.line();
    row()
        .key(format!("devtools-event-{}", e.seq))
        .role("row")
        .label(format!("{} {}", clock(e.at_ms), line))
        .w_full()
        .gap(8.0)
        .child(text(clock(e.at_ms)).font(type_::MONO_CAPTION).color(t.text_secondary))
        .child(text(line).font(type_::MONO_CAPTION).color(level_color(e.level, t)).truncate().grow(1.0).min_w(0.0))
}

fn field(ed: &TextEdit, key: &str, label: &str, placeholder: &str, t: Theme) -> El {
    rune::text_input(ed, type_::BODY)
        .key(key.to_owned())
        .label(label.to_owned())
        .single_line()
        .placeholder(placeholder.to_owned(), t.text_secondary)
        .color(t.text)
        .px(8.0)
        .py(3.0)
        .radius(radius::SM)
        .fill(t.control_off)
}

pub fn view(s: &State, t: Theme) -> El {
    let ui = &s.devtools.console;
    let f = &ui.console.filter;
    let (shown, total, dropped) = {
        let r = ring();
        let shown: Vec<Event> = {
            let v = ui.console.visible(&r);
            v[v.len().saturating_sub(ROWS)..].iter().map(|e| (*e).clone()).collect()
        };
        (shown, r.len(), r.dropped())
    };
    let mut levels = row().key("devtools-levels").gap(3.0).center_y();
    for l in Level::ALL {
        let press: fn(&mut State) = match l {
            Level::Trace => |s| flip_level(s, Level::Trace),
            Level::Debug => |s| flip_level(s, Level::Debug),
            Level::Info => |s| flip_level(s, Level::Info),
            Level::Warn => |s| flip_level(s, Level::Warn),
            Level::Error => |s| flip_level(s, Level::Error),
        };
        levels = levels.child(chip(
            &format!("devtools-level-{}", l.name()),
            &l.name().to_uppercase(),
            &format!("Show {} events", l.name()),
            Some(f.shows_level(l)),
            t,
            press,
        ));
    }
    let bar = row()
        .key("devtools-console-bar")
        .w_full()
        .px(8.0)
        .py(4.0)
        .gap(6.0)
        .center_y()
        .child(levels)
        .child(
            field(&ui.target, "devtools-target", "Show only these targets", "target", t)
                .w(150.0)
                .on_edit(|s: &mut State| &mut s.devtools.console.target)
                .on_input_change(edited),
        )
        .child(
            field(&ui.find, "devtools-find", "Find in the log", "find", t)
                .grow(1.0)
                .min_w(80.0)
                .on_edit(|s: &mut State| &mut s.devtools.console.find)
                .on_input_change(edited),
        )
        .child(chip("devtools-case", "Aa", "Match case", Some(f.is_case_sensitive()), t, set_case))
        .child(chip("devtools-regex", ".*", "Regular expression", Some(f.is_regex()), t, set_regex))
        .child(chip(
            "devtools-pause",
            if ui.console.is_paused() { "Resume" } else { "Pause" },
            if ui.console.is_paused() { "Follow new events again" } else { "Stop adding new events to the view" },
            Some(ui.console.is_paused()),
            t,
            pause_or_resume,
        ))
        .child(chip("devtools-clear", "Clear", "Hide what is shown now", None, t, clear));
    let mut list = col().key("devtools-events").w_full().gap(1.0).px(8.0);
    for e in &shown {
        list = list.child(event_row(e, t));
    }
    if shown.is_empty() {
        list = list.child(text("Nothing matches").key("devtools-empty").font(type_::BODY).color(t.text_secondary));
    }
    let status = match f.error() {
        Some(e) => (format!("Not a pattern: {e}"), true),
        None => (
            format!("{} of {total} events{}", shown.len(), if dropped > 0 { format!(" ({dropped} older dropped)") } else { String::new() }),
            false,
        ),
    };
    let reply = ui.reply.clone().unwrap_or_else(|| ("Type help for the commands".to_owned(), false));
    let command = field(&ui.command, "devtools-command", "Console command", "Command: help lists them", t)
        .w_full()
        .align_y(Align::Center)
        .on_edit(|s: &mut State| &mut s.devtools.console.command)
        .on_input_key(command_key);
    col()
        .key("devtools-console")
        .w_full()
        .gap(4.0)
        .child(bar)
        .child(
            text(status.0)
                .key("devtools-status")
                .font(type_::LABEL)
                .color(if status.1 { rune::tok::accent(2, true) } else { t.text_secondary })
                .px(8.0),
        )
        .child(list.scroll(ScrollSpec { stick_bottom: !ui.console.is_paused() }).w_full().grow(1.0).min_h(0.0))
        .child(
            col()
                .w_full()
                .px(8.0)
                .pb(6.0)
                .gap(3.0)
                .child(
                    text(reply.0.clone())
                        .key("devtools-reply")
                        .role("status")
                        .label(reply.0)
                        .live_region(LiveRegion::Polite)
                        .font(type_::MONO_CAPTION)
                        .color(if reply.1 { rune::tok::accent(2, true) } else { t.text_secondary })
                        .wrap(),
                )
                .child(command),
        )
}
