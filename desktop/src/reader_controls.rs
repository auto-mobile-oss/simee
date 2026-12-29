//! The Accessibility pane's screen reader controls (#673), on both platforms: a switch for TalkBack
//! or VoiceOver, Previous and Next with the reader's own gestures, Activate (its double tap on
//! Android, the accessibility activate action on iOS), and what it says of the element its focus is on.
//!
//! - The switch is `accessibility`'s field for the platform, read when the pane opens and after a
//!   press; the moves are `screen_reader_nav`, on the panel's tools lane, one at a time.
//! - The moves are dimmed until the switch reads on, and while a call is out.
//! - The words are the method's announcement: composed, not heard. A move that went nowhere, a
//!   focus that couldn't be read and a refused call each say so in place of a guess.
//! - Everything here is one device's: an answer for another is dropped by [`crate::debug`], and a
//!   device switch forgets it.

use rune::tok::{self, Theme, radius, type_};
use rune::{El, col, el, row, text};
use serde_json::{Value, json};

use crate::State;
use crate::debug::{DebugAction, act};

/// What a press asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Set(bool),
    /// One of `screen_reader_nav`'s actions.
    Move(&'static str),
}

/// The controls' state, kept in [`crate::debug::Debug`].
#[derive(Debug, Default)]
pub struct ReaderControls {
    /// Whether the reader runs; `None` until it was read.
    pub on: Option<bool>,
    /// Calls out.
    pub out: u32,
    /// What it says of the element its focus is on.
    pub says: Option<String>,
    /// What to know about the last move: it went nowhere, or a prompt is in the way.
    pub note: Option<String>,
    pub error: Option<String>,
}

/// The platform's reader: `accessibility`'s field, and its name.
fn reader(android: bool) -> (&'static str, &'static str) {
    if android { ("talkback", "TalkBack") } else { ("voiceover", "VoiceOver") }
}

impl ReaderControls {
    /// The call for `op`: its method and parameters.
    pub fn call(op: Op, android: bool) -> (&'static str, Value) {
        match op {
            Op::Set(on) => ("accessibility", json!({reader(android).0: on})),
            Op::Move(action) => ("screen_reader_nav", json!({"action": action})),
        }
    }

    /// `accessibility`'s answer: whether the reader is on now.
    pub fn read(&mut self, value: &Value, android: bool) {
        self.out = self.out.saturating_sub(1);
        self.error = None;
        let on = value["fields"][reader(android).0]["value"].as_bool();
        if on != Some(true) {
            self.says = None;
        }
        self.on = on;
        self.note = value["blocking_prompt"]
            .is_object()
            .then(|| "Android asks a permission over the app: answer it on the screen first.".to_owned());
    }

    /// `screen_reader_nav`'s answer.
    pub fn moved(&mut self, value: &Value) {
        self.out = self.out.saturating_sub(1);
        self.error = value["focus_error"].as_str().map(|e| format!("The focus can't be read: {e}"));
        self.note = value["note"].as_str().map(str::to_owned);
        self.says =
            value["focused"]["announcement"].as_str().map(|a| if a.is_empty() { "(an element with no words)" } else { a }.to_owned());
    }

    /// A refused call: what the last move said isn't known to hold any more.
    pub fn failed(&mut self, error: String) {
        self.out = self.out.saturating_sub(1);
        self.says = None;
        self.note = None;
        self.error = Some(error);
    }

    /// Whether the move buttons take a press.
    pub fn moves(&self) -> bool {
        self.on == Some(true) && self.out == 0
    }
}

fn button(key: &'static str, word: &'static str, help: String, live: bool, t: Theme) -> El {
    row()
        .key(key)
        .role("button")
        .label(help.clone())
        .help(help)
        .h(28.0)
        .px(8.0)
        .center()
        .radius(radius::SM)
        .fill(t.control_off)
        .hover(t.hover)
        .opacity(if live { 1.0 } else { 0.5 })
        .child(text(word).font(type_::LABEL).color(t.text))
}

/// The section, over the tree.
pub fn section(s: &State, t: Theme) -> El {
    let c = &s.debug.reader;
    let (_, name) = reader(s.debug.android);
    let on = c.on == Some(true);
    let ready = c.on.is_some() && c.out == 0;
    let word = match (c.on, c.out) {
        (None, 0) => "Not read",
        (None, _) => "Reading…",
        (Some(true), _) => "On",
        (Some(false), _) => "Off",
    };
    let mut switch = button("reader-toggle", word, format!("Turn {name} {}", if on { "off" } else { "on" }), ready, t).checked(on);
    if on {
        switch = switch.fill(tok::accent(0, true));
    }
    if ready {
        switch = switch.on_press(act::<State>(DebugAction::Reader(Op::Set(!on))));
    }
    let mut moves = row().w_full().gap(6.0);
    for (key, word, action) in
        [("reader-previous", "Previous", "previous"), ("reader-next", "Next", "next"), ("reader-activate", "Activate", "activate")]
    {
        let help = match action {
            "activate" => format!("Activate the element {name} is on"),
            _ => format!("Move {name} to the {action} element"),
        };
        let mut b = button(key, word, help, c.moves(), t);
        if c.moves() {
            b = b.on_press(act::<State>(DebugAction::Reader(Op::Move(action))));
        }
        moves = moves.child(b);
    }
    let mut out = col()
        .key("reader-controls")
        .w_full()
        .gap(6.0)
        .child(text("SCREEN READER").font(type_::SECTION).color(t.text_secondary))
        .child(row().w_full().gap(8.0).center_y().child(text(name).font(type_::BODY).color(t.text)).child(el().grow(1.0)).child(switch))
        .child(moves);
    if let Some(says) = c.says.as_ref().filter(|_| on) {
        out = out.child(text(format!("“{says}”")).key("reader-says").font(type_::BODY).color(t.text).w_full().wrap());
    }
    if let Some(note) = &c.note {
        out = out.child(text(note.clone()).key("reader-note").font(type_::LABEL).color(t.text_secondary).w_full().wrap());
    }
    if let Some(e) = &c.error {
        out = out.child(text(e.clone()).key("reader-error").font(type_::LABEL).color(tok::accent(2, true)).w_full().wrap());
    }
    out
}

/// `pane-accessibility-reader`: the reader on, its focus on the switch.
pub fn scene(s: &mut State) {
    crate::sidebar::scene(s, crate::sidebar::PaneId::Accessibility, false, true);
    let says = if s.debug.android { "Off, Airplane mode, Switch" } else { "Airplane mode, off, switch button" };
    s.debug.reader = ReaderControls { on: Some(true), says: Some(says.into()), ..ReaderControls::default() };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Action;
    use crate::registry::testing::{info, press, window};
    use crate::sidebar::PaneId;

    fn text_of(rt: &rune::Runtime<State>, key: &str) -> String {
        info(rt, key).and_then(|e| e.text).unwrap_or_default()
    }

    /// The pane with its reader read as `on`; presses stay queued.
    fn pane(on: Option<bool>, android: bool) -> rune::Runtime<State> {
        let mut rt = window(if android {
            |s| crate::sidebar::scene(s, PaneId::Accessibility, true, false)
        } else {
            |s| crate::sidebar::scene(s, PaneId::Accessibility, false, true)
        });
        rt.poll = None;
        rt.update(|s, _| {
            s.debug.reader.on = on;
            s.actions.clear();
        });
        crate::registry::testing::settle(&mut rt);
        rt
    }

    fn sent(rt: &mut rune::Runtime<State>, key: &str) -> Vec<Op> {
        press(rt, key);
        let ops = rt.state.actions.iter().filter_map(|a| match a {
            Action::Debug(DebugAction::Reader(op)) => Some(*op),
            _ => None,
        });
        let ops = ops.collect();
        rt.state.actions.clear();
        ops
    }

    #[test]
    fn the_controls_send_the_platforms_calls() {
        assert_eq!(ReaderControls::call(Op::Set(true), true), ("accessibility", json!({"talkback": true})));
        assert_eq!(ReaderControls::call(Op::Set(false), false), ("accessibility", json!({"voiceover": false})));
        assert_eq!(ReaderControls::call(Op::Move("next"), true), ("screen_reader_nav", json!({"action": "next"})));
    }

    #[test]
    fn each_control_sends_its_move_once_the_reader_is_on() {
        for android in [false, true] {
            let mut rt = pane(Some(true), android);
            assert_eq!(sent(&mut rt, "reader-next"), [Op::Move("next")]);
            assert_eq!(sent(&mut rt, "reader-previous"), [Op::Move("previous")]);
            assert_eq!(sent(&mut rt, "reader-activate"), [Op::Move("activate")]);
            assert_eq!(sent(&mut rt, "reader-toggle"), [Op::Set(false)]);
            let mut rt = pane(Some(false), android);
            assert!(sent(&mut rt, "reader-next").is_empty(), "its gestures would be plain touches");
            assert_eq!(sent(&mut rt, "reader-toggle"), [Op::Set(true)]);
            let mut rt = pane(None, android);
            assert!(sent(&mut rt, "reader-toggle").is_empty(), "not a state to toggle yet");
        }
    }

    #[test]
    fn the_section_says_what_the_reader_does_and_why_it_cant() {
        let mut rt = window(scene);
        rt.poll = None;
        assert_eq!(text_of(&rt, "reader-says"), "“Airplane mode, off, switch button”");
        let mut show = |f: fn(&mut ReaderControls)| {
            rt.update(|s, _| f(&mut s.debug.reader));
            crate::registry::testing::settle(&mut rt);
            (text_of(&rt, "reader-says"), text_of(&rt, "reader-note"), text_of(&rt, "reader-error"))
        };
        let end = show(|c| c.moved(&json!({"moved": false, "note": "the end of the screen", "focused": {"announcement": "Send, button"}})));
        assert_eq!(end, ("“Send, button”".into(), "the end of the screen".into(), String::new()));
        let unread = show(|c| c.moved(&json!({"moved": null, "focused": null, "focus_error": "AX error -25205"})));
        assert_eq!(unread, (String::new(), String::new(), "The focus can't be read: AX error -25205".into()));
        // Off: nothing it said stays.
        let off = show(|c| {
            c.moved(&json!({"focused": {"announcement": "Send, button"}}));
            c.read(&json!({"fields": {"voiceover": {"value": false}}}), false);
        });
        assert_eq!(off, Default::default());
        let failed = show(|c| {
            c.moved(&json!({"note": "the end of the screen", "focused": {"announcement": "Send, button"}}));
            c.failed("VoiceOver is off".into());
        });
        assert_eq!(failed, (String::new(), String::new(), "VoiceOver is off".into()), "no old words beside a new error");
    }

    #[test]
    fn a_first_talkback_says_its_prompt_is_in_the_way() {
        let mut c = ReaderControls { out: 1, ..Default::default() };
        c.read(&json!({"fields": {"talkback": {"value": true}}, "blocking_prompt": {"package": "p", "activity": "a"}}), true);
        assert!(c.moves() && c.note.as_deref().is_some_and(|n| n.contains("permission")), "{c:?}");
    }
}
