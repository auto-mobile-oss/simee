//! The Accessibility pane's screen reader controls (#673), on both platforms: a switch for TalkBack
//! or VoiceOver, Previous and Next with the reader's own gestures, Activate (its double tap on
//! Android, the accessibility activate action on iOS), and what it says of the element its focus is on.
//!
//! - The switch is `accessibility`'s field for the platform, read when the pane opens and after a
//!   press; the moves are `screen_reader_nav`, on the panel's tools lane, one at a time.
//! - The moves are dimmed until the switch reads on, and while a call is out.
//! - The words are the method's announcement: composed, not heard. A move that went nowhere, a
//!   focus that couldn't be read and a refused call each say so in place of a guess.
//! - The element a move went to is outlined on the device's picture ([`crate::reader_outline`]).
//! - Everything here is one device's: an answer for another is dropped by [`crate::debug`], and a
//!   device switch forgets it.

use rune::tok::{self, Theme, radius, type_};
use rune::{El, col, el, row, text};
use serde_json::{Value, json};
use sim_core::a11y::Bounds;
use sim_core::a11y::wire::Frame;

use crate::State;
use crate::debug::{DebugAction, act};
use crate::reader_outline::Outline;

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
    /// The element the last move went to, until the reader is off or the screen changed.
    outline: Option<Outline>,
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
            self.outline = None;
        }
        self.on = on;
        self.note = value["blocking_prompt"]
            .is_object()
            .then(|| "Android asks a permission over the app: answer it on the screen first.".to_owned());
    }

    /// `screen_reader_nav`'s answer, which came at `now_ns` (`sim_hostclock::mono_ns()`).
    pub fn moved(&mut self, value: &Value, now_ns: u64) {
        self.outline = Outline::of(value, now_ns).filter(|_| self.on == Some(true));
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
        self.outline = None;
        self.note = None;
        self.error = Some(error);
    }

    /// The feed's newest frame, if it has one: whether the outlined element is still there.
    pub fn saw(&mut self, frame: Option<&Frame>) {
        let (Some(o), Some(f)) = (&mut self.outline, frame) else { return };
        if f.observe().is_ok_and(|f| !o.frame(&f)) {
            self.outline = None;
        }
    }

    /// The box to draw on the picture, and its display's size.
    pub fn outlined(&self) -> Option<(Bounds, (f32, f32))> {
        self.outline.as_ref()?.shown()
    }

    /// Whether the move buttons take a press.
    pub fn moves(&self) -> bool {
        self.on == Some(true) && self.out == 0
    }
}

/// Each poll: the outline goes when the picture turned, folded, or isn't the device's own (CarPlay
/// or the Android Auto head unit in its place). True when it went.
pub fn tidy(s: &mut State) -> bool {
    if s.debug.reader.outline.is_none() {
        return false;
    }
    let now = (s.car_view().is_none() && !s.carplay_shown()).then(|| s.screen_view());
    let gone = s.debug.reader.outline.as_mut().is_some_and(|o| !o.picture(now));
    if gone {
        s.debug.reader.outline = None;
    }
    gone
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

/// `screen_reader_nav`'s answer for a move onto the demo's Airplane mode switch.
fn demo_move(s: &State) -> Value {
    let (w, h) = s.screen_size();
    let frame = crate::a11y_pane::demo_frame(s.debug.android, "", w as i32, h as i32);
    let n = &frame.windows[0].root.as_ref().expect("the demo has a tree").children[2].children[2];
    let says = if s.debug.android { "Off, Airplane mode, Switch" } else { "Airplane mode, off, switch button" };
    json!({"moved": true, "focused": {"window": 1, "key": n.key, "label": n.label, "bounds": n.bounds, "announcement": says}})
}

/// `pane-accessibility-reader`: the reader on, its focus on the switch, which is outlined; Bluetooth
/// is selected in the tree, for the two outlines side by side.
pub fn scene(s: &mut State) {
    crate::sidebar::scene(s, crate::sidebar::PaneId::Accessibility, false, true);
    demo_outlines(s);
}

/// The demo's move and selection, over the frame the pane holds.
fn demo_outlines(s: &mut State) {
    let (w, h) = s.screen_size();
    s.debug.a11y.model.pick((w / 2) as i32, (0.24 * h as f32 + 0.075 * h as f32 * 1.5) as i32);
    s.debug.reader = ReaderControls { on: Some(true), ..ReaderControls::default() };
    let answer = demo_move(s);
    s.debug.reader.moved(&answer, 0);
    s.debug.reader.saw(s.debug.a11y.newest());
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
        let end =
            show(|c| c.moved(&json!({"moved": false, "note": "the end of the screen", "focused": {"announcement": "Send, button"}}), 0));
        assert_eq!(end, ("“Send, button”".into(), "the end of the screen".into(), String::new()));
        let unread = show(|c| c.moved(&json!({"moved": null, "focused": null, "focus_error": "AX error -25205"}), 0));
        assert_eq!(unread, (String::new(), String::new(), "The focus can't be read: AX error -25205".into()));
        // Off: nothing it said stays.
        let off = show(|c| {
            c.moved(&json!({"focused": {"announcement": "Send, button"}}), 0);
            c.read(&json!({"fields": {"voiceover": {"value": false}}}), false);
        });
        assert_eq!(off, Default::default());
        let failed = show(|c| {
            c.moved(&json!({"note": "the end of the screen", "focused": {"announcement": "Send, button"}}), 0);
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

    /// The box over the screen `key` names, as shares of the screen (x, y, width, height).
    fn boxed(rt: &rune::Runtime<State>, key: &str) -> Option<[f32; 4]> {
        let r = info(rt, key)?.rect;
        let s = info(rt, "device-screen").expect("the screen").rect;
        Some([(r[0] - s[0]) / s[2], (r[1] - s[1]) / s[3], r[2] / s[2], r[3] / s[3]])
    }

    #[test]
    fn a_moves_element_is_outlined_where_it_is_beside_the_trees_own_outline() {
        let mut rt = window(scene);
        rt.poll = None;
        let near = |a: [f32; 4], b: [f32; 4]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.01);
        let reader = boxed(&rt, "reader-outline").expect("the switch is outlined");
        assert!(near(reader, [0.0, 0.39, 1.0, 0.07]), "{reader:?}");
        let selected = boxed(&rt, "a11y-outline").expect("the selected row is outlined too");
        assert!(near(selected, [0.0, 0.315, 1.0, 0.07]), "{selected:?}");
        // The reader off, a refused call, a focus on nothing: no box.
        for f in [
            (|c| c.read(&json!({"fields": {"voiceover": {"value": false}}}), false)) as fn(&mut ReaderControls),
            |c| c.failed("VoiceOver is off".into()),
            |c| c.moved(&json!({"moved": false, "focused": null}), 0),
        ] {
            rt.update(|s, _| {
                let answer = demo_move(s);
                s.debug.reader.on = Some(true);
                s.debug.reader.moved(&answer, 0);
                s.debug.reader.saw(s.debug.a11y.newest());
            });
            crate::registry::testing::settle(&mut rt);
            assert!(boxed(&rt, "reader-outline").is_some());
            rt.update(|s, _| f(&mut s.debug.reader));
            crate::registry::testing::settle(&mut rt);
            assert!(boxed(&rt, "reader-outline").is_none());
        }
        assert!(boxed(&rt, "a11y-outline").is_some(), "the tree's own stays");
    }

    #[test]
    fn a_downscaled_picture_gets_the_box_in_its_place() {
        // emu streams a large panel downscaled: the frame's display is twice the shown screen.
        let mut rt = window(|s| {
            crate::sidebar::scene(s, PaneId::Accessibility, true, false);
            let udid = s.selected.clone().expect("a device");
            let (w, h) = s.screen_size();
            let frame = crate::a11y_pane::demo_frame(true, &udid, 2 * w as i32, 2 * h as i32);
            s.debug.a11y.took(&udid, &serde_json::to_value(&frame).unwrap());
            s.debug.reader.on = Some(true);
            let mut answer = demo_move(s);
            answer["focused"]["bounds"] = json!(frame.windows[0].root.as_ref().unwrap().children[2].children[2].bounds);
            s.debug.reader.moved(&answer, 0);
            s.debug.reader.saw(s.debug.a11y.newest());
        });
        rt.poll = None;
        let b = boxed(&rt, "reader-outline").expect("outlined");
        assert!((b[1] - 0.39).abs() < 0.01 && (b[2] - 1.0).abs() < 0.01, "{b:?}");
    }

    #[test]
    fn the_outline_goes_with_the_pane_the_device_and_the_picture() {
        let shown = |f: fn(&mut State)| {
            let mut rt = window(scene);
            rt.poll = None;
            rt.update(|s, _| {
                assert!(!tidy(s));
                f(s);
                tidy(s);
            });
            crate::registry::testing::settle(&mut rt);
            boxed(&rt, "reader-outline").is_some()
        };
        assert!(shown(|_| {}));
        assert!(!shown(|s| s.debug.pane = Some(PaneId::Logs)), "another pane");
        assert!(!shown(|s| s.debug.aim("another", false)), "another device");
        assert!(!shown(|s| s.offline_turn = sim_core::rotation::Rotation::Deg90), "turned");
        assert!(!shown(|s| s.offline_size = (s.offline_size.0 * 2, s.offline_size.1)), "unfolded");
        assert!(!shown(|s| s.debug.a11y.failed("x", "the feed ended".into())), "changes can't be noticed any more");
    }

    /// `base` with the pane open on the demo's tree and move.
    fn over(s: &mut State, base: fn(&mut State)) {
        base(s);
        s.prefs.current.pane = Some(PaneId::Accessibility);
        s.debug.pane = Some(PaneId::Accessibility);
        crate::a11y_pane::demo(s);
        demo_outlines(s);
    }

    #[test]
    fn the_poll_drops_the_outline_when_the_picture_turns() {
        let mut rt = window(scene);
        assert!(rt.state.debug.reader.outlined().is_some(), "polls keep it while nothing changes");
        rt.update(|s, _| s.offline_turn = sim_core::rotation::Rotation::Deg90);
        crate::registry::testing::settle(&mut rt);
        assert_eq!(rt.state.debug.reader.outlined(), None);
    }

    #[test]
    fn a_move_while_carplay_shows_draws_nothing_on_its_picture() {
        let rt = window(|s| over(s, crate::bodies::carplay_scene));
        assert!(rt.state.carplay_shown());
        assert!(info(&rt, "device-screen").is_some() && info(&rt, "reader-outline").is_none());
    }

    #[test]
    fn a_duos_inner_screen_and_the_3d_view_have_the_box_in_its_place() {
        let views: [fn(&mut State); 2] = [
            |s| over(s, crate::bodies::duo_scene),
            |s| {
                scene(s);
                s.scene.view3d = crate::scene::Toggle { on: true, supported: true, ..crate::scene::Toggle::default() };
            },
        ];
        for (n, view) in views.into_iter().enumerate() {
            let rt = window(view);
            assert_eq!(rt.state.scene.view3d.on, n == 1);
            let b = boxed(&rt, "reader-outline").expect("outlined");
            assert!(b.iter().zip([0.0, 0.39, 1.0, 0.07]).all(|(a, b)| (a - b).abs() < 0.01), "view {n}: {b:?}");
        }
    }
}
