//! Which element's box the Accessibility pane outlines for TalkBack or VoiceOver after a move made
//! there (#6047): the state alone, no drawing ([`crate::a11y_pane::layer`] draws it) and no reads.
//!
//! - A move's answer names the element (window, key, label, box). The box shows once a frame of the
//!   pane's own feed has that element at that box, on the frame's first display (the one on the
//!   stage): the answer doesn't say which display the box is on.
//! - A frame read before the answer may be older than the move: without the element at the box the
//!   move answered it only hides the box. One read after it, without the element or with the reader's focus elsewhere, ends it.
//! - The feed may report the move's own change (a switch turned, a list still scrolling) for
//!   [`SETTLES_NS`] after the answer: until then the box follows its element. After that any change
//!   of what the screen shows ends it, by [`screen_reader::signature`], which leaves the status bar
//!   out, as `screen_reader_nav` does.
//! - The picture turning, folding or giving way to another screen ends it at once.

use serde_json::Value;
use sim_core::a11y::Bounds;
use sim_core::a11y::screen_reader;
use sim_core::a11y::wire::{Node, ObserveFrame};
use sim_core::rotation::Rotation;

/// How long after a move's answer a frame may still show the move's own change: past the feed's
/// longest wait for a quiet screen (2 s) and its read (docs/observe.md "Debounce").
pub const SETTLES_NS: u64 = 3_000_000_000;

/// The picture as the stage shows it: its size and turn; `None` when it isn't the device's screen.
pub type Picture = Option<((u32, u32), Rotation)>;

/// The element the last move answered, until something says the reader or the screen moved on.
#[derive(Clone, Debug, PartialEq)]
pub struct Outline {
    window: i64,
    key: String,
    label: Option<String>,
    bounds: Bounds,
    /// When the answer came, on the clock of a frame's `captured_ns`.
    at_ns: u64,
    /// The newest frame's sight of the element; `None` hides the box.
    seen: Option<Seen>,
    /// The picture when the box was first looked at.
    picture: Option<Picture>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Seen {
    signature: u64,
    bounds: Bounds,
    display: (f32, f32),
}

/// A box that has an area.
fn solid(b: &Bounds) -> bool {
    b.width > 0 && b.height > 0
}

impl Outline {
    /// The element of a `screen_reader_nav` answer that came at `at_ns`; `None` when the focus is
    /// on none, couldn't be read, or is on an element with no box.
    pub fn of(answer: &Value, at_ns: u64) -> Option<Outline> {
        if answer["focus_error"].is_string() {
            return None;
        }
        let f = &answer["focused"];
        Some(Outline {
            window: f["window"].as_i64()?,
            key: f["key"].as_str()?.to_owned(),
            label: f["label"].as_str().map(str::to_owned),
            bounds: serde_json::from_value(f["bounds"].clone()).ok().filter(solid)?,
            at_ns,
            seen: None,
            picture: None,
        })
    }

    /// The feed's newest frame. False: the outline is over.
    pub fn frame(&mut self, f: &ObserveFrame) -> bool {
        let settling = f.captured_ns <= self.at_ns.saturating_add(SETTLES_NS);
        // `captured_ns` is when the read ended: whether it also began after the answer.
        let fresh = f.captured_ns.saturating_sub(f.read_ms.saturating_mul(1_000_000)) > self.at_ns;
        let now = self.find(f, settling && fresh);
        let (Some(now), true) = (now, self.has_focus(f)) else {
            self.seen = None;
            return !fresh;
        };
        if !settling && self.seen.is_some_and(|s| s.signature != now.signature) {
            return false;
        }
        self.bounds = now.bounds;
        self.seen = Some(now);
        true
    }

    /// The picture now. False: it is another one, and the outline is over.
    pub fn picture(&mut self, now: Picture) -> bool {
        now.is_some() && *self.picture.get_or_insert(now) == now
    }

    /// The box to draw and the size of the display it is on, in the device's pixels.
    pub fn shown(&self) -> Option<(Bounds, (f32, f32))> {
        self.seen.map(|s| (s.bounds, s.display))
    }

    /// Whether the reader's focus may be on the element: only Android's feed says where it is.
    fn has_focus(&self, f: &ObserveFrame) -> bool {
        screen_reader::focused(f).is_none_or(|(w, n)| w.id == self.window && n.key == self.key)
    }

    /// The element in `f`, at its box, or with `anywhere` at the box it has now.
    fn find(&self, f: &ObserveFrame, anywhere: bool) -> Option<Seen> {
        let d = f.displays.first().filter(|d| d.width > 0 && d.height > 0)?;
        let w = f.windows.iter().find(|w| w.id == self.window && w.display == d.id)?;
        let on_display =
            |b: &Bounds| solid(b) && b.x < d.width && b.y < d.height && b.x.saturating_add(b.width) > 0 && b.y.saturating_add(b.height) > 0;
        let boxes = w.root.as_ref()?.walk().into_iter().filter(|n| self.is(n)).filter_map(|n| n.bounds).filter(on_display);
        let mut boxes = boxes.collect::<Vec<_>>().into_iter();
        let bounds = boxes.clone().find(|b| *b == self.bounds).or_else(|| boxes.next().filter(|_| anywhere))?;
        Some(Seen { signature: screen_reader::signature(f), bounds, display: (d.width as f32, d.height as f32) })
    }

    /// Whether `n` is the element: its key, and its own label where both have one (a list that
    /// recycles its rows gives a key to another row).
    fn is(&self, n: &Node) -> bool {
        let own = n.label.as_deref().map(str::trim).filter(|l| !l.is_empty());
        n.key == self.key && own.zip(self.label.as_deref()).is_none_or(|(a, b)| a == b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const AT: u64 = 10_000_000_000;
    /// Just after the answer, and after the move's own change can still come.
    const SOON: u64 = AT + 500_000_000;
    const LATER: u64 = AT + SETTLES_NS + 1;

    /// The demo's frame on a 100 by 200 display, read at `ns`, after `edit`.
    fn frame(ns: u64, edit: impl FnOnce(&mut Value)) -> ObserveFrame {
        let mut v = serde_json::to_value(crate::a11y_pane::demo_frame(false, "A", 100, 200)).unwrap();
        v["captured_ns"] = json!(ns);
        edit(&mut v);
        ObserveFrame::from_value(&v).unwrap()
    }

    fn row(v: &mut Value, n: usize) -> &mut Value {
        &mut v["windows"][0]["root"]["children"][2]["children"][n]
    }

    /// The answer of a move onto the Bluetooth row.
    fn answer() -> Value {
        let v = serde_json::to_value(crate::a11y_pane::demo_frame(false, "A", 100, 200)).unwrap();
        let n = &v["windows"][0]["root"]["children"][2]["children"][1];
        json!({"moved": true, "focused": {"window": 1, "key": n["key"], "label": n["label"], "bounds": n["bounds"], "announcement": "Bluetooth"}})
    }

    fn outline() -> Outline {
        Outline::of(&answer(), AT).expect("an element with a box")
    }

    /// An outline the feed has confirmed.
    fn drawn() -> Outline {
        let mut o = outline();
        assert!(o.frame(&frame(AT - 1, |_| {})));
        assert!(o.shown().is_some());
        o
    }

    #[test]
    fn it_shows_once_the_feed_has_the_element_at_its_box() {
        let mut o = outline();
        assert_eq!(o.shown(), None, "no frame yet says where it is");
        assert!(o.frame(&frame(AT - 1, |_| {})));
        let (b, display) = o.shown().unwrap();
        assert_eq!(json!(b), answer()["focused"]["bounds"]);
        assert_eq!(display, (100.0, 200.0));
    }

    #[test]
    fn an_element_with_no_box_has_none() {
        for bounds in [Value::Null, json!({"x": 1, "y": 1, "width": 0, "height": 5}), json!({"x": 1, "y": 1, "width": 5, "height": 0})] {
            let mut a = answer();
            a["focused"]["bounds"] = bounds;
            assert_eq!(Outline::of(&a, AT), None);
        }
        assert_eq!(Outline::of(&json!({"moved": false, "focused": null}), AT), None);
        let mut a = answer();
        a["focus_error"] = json!("AX error -25205");
        assert_eq!(Outline::of(&a, AT), None, "where the focus is isn't known");
        // A box wholly off the display, though the tree has it.
        let away = json!({"x": 0, "y": 200, "width": 100, "height": 14});
        let mut a = answer();
        a["focused"]["bounds"] = away.clone();
        let mut o = Outline::of(&a, AT).unwrap();
        o.frame(&frame(AT, |v| row(v, 1)["bounds"] = away));
        assert_eq!(o.shown(), None);
    }

    #[test]
    fn an_element_on_another_display_isnt_drawn_on_this_one() {
        let mut o = outline();
        assert!(!o.frame(&frame(SOON, |v| v["windows"][0]["display"] = json!(2))));
        assert_eq!(o.shown(), None);
    }

    #[test]
    fn a_frame_from_before_the_move_hides_it_and_a_later_one_shows_it() {
        let mut o = outline();
        let gone = |v: &mut Value| *row(v, 1) = row(v, 0).clone();
        assert!(o.frame(&frame(AT - 1, gone)), "the list hadn't scrolled to it yet");
        assert_eq!(o.shown(), None);
        // A read that began before the answer and ended after it is no newer.
        assert!(o.frame(&frame(AT + 5_000_000, |v| {
            gone(v);
            v["read_ms"] = json!(18);
        })));
        assert_eq!(o.shown(), None);
        assert!(o.frame(&frame(SOON, |_| {})));
        assert!(o.shown().is_some());
    }

    #[test]
    fn a_frame_from_before_a_scroll_doesnt_draw_the_old_place() {
        // Next scrolled the list: the held frame has the element where it was before.
        let before = |v: &mut Value| row(v, 1)["bounds"] = json!({"x": 0, "y": 120, "width": 100, "height": 14});
        let mut o = outline();
        assert!(o.frame(&frame(AT - 1, before)));
        assert_eq!(o.shown(), None);
        assert!(o.frame(&frame(AT + 5_000_000, before)), "a read the answer came during");
        assert_eq!(o.shown(), None);
        assert!(o.frame(&frame(SOON, |_| {})));
        assert_eq!(json!(o.shown().unwrap().0), answer()["focused"]["bounds"]);
    }

    #[test]
    fn it_ends_when_the_screen_has_the_element_no_more() {
        assert!(!drawn().frame(&frame(SOON, |v| row(v, 1)["key"] = json!("k-other"))));
        assert!(!drawn().frame(&frame(SOON, |v| row(v, 1)["label"] = json!("Display"))), "a recycled row");
        assert!(!drawn().frame(&frame(SOON, |v| v["windows"][0]["id"] = json!(7))), "another window");
    }

    #[test]
    fn the_moves_own_change_keeps_it_and_a_later_one_ends_it() {
        let toggled = |v: &mut Value| row(v, 1)["value"] = json!("Off");
        let mut o = drawn();
        assert!(o.frame(&frame(SOON, toggled)), "what Activate did");
        assert!(o.frame(&frame(LATER, toggled)), "nothing new since");
        assert!(!o.frame(&frame(LATER, |_| {})), "changed again");
        // The list was still scrolling when the move answered.
        let moved = json!({"x": 0, "y": 40, "width": 100, "height": 14});
        let mut o = drawn();
        assert!(o.frame(&frame(SOON, |v| row(v, 1)["bounds"] = moved.clone())));
        assert_eq!(json!(o.shown().unwrap().0), moved);
        assert!(!drawn().frame(&frame(LATER, |v| row(v, 1)["bounds"] = moved)), "scrolled by hand");
    }

    #[test]
    fn a_status_bar_clock_doesnt_end_it() {
        let bar = |time: &'static str| {
            move |v: &mut Value| {
                let mut w = v["windows"][0].clone();
                w["id"] = json!(2);
                w["kind"] = json!("status_bar");
                w["root"]["children"] = json!([]);
                w["root"]["label"] = json!(time);
                v["windows"].as_array_mut().unwrap().push(w);
            }
        };
        let mut o = outline();
        assert!(o.frame(&frame(SOON, bar("9:41"))));
        assert!(o.frame(&frame(LATER, bar("9:42"))));
        assert!(o.shown().is_some());
    }

    #[test]
    fn androids_focus_on_another_element_ends_it() {
        let on = |n: usize| move |v: &mut Value| row(v, n)["native"]["flags"] = json!([screen_reader::FOCUS_FLAG]);
        let mut o = outline();
        assert!(o.frame(&frame(AT - 1, on(0))), "before the move");
        assert_eq!(o.shown(), None);
        assert!(o.frame(&frame(SOON, on(1))));
        assert!(o.shown().is_some());
        assert!(!o.frame(&frame(SOON, on(2))), "moved by hand");
    }

    #[test]
    fn a_picture_that_turns_folds_or_goes_ends_it() {
        let upright = Some(((100, 200), Rotation::Deg0));
        for other in [Some(((200, 100), Rotation::Deg90)), Some(((100, 200), Rotation::Deg180)), Some(((180, 200), Rotation::Deg0)), None] {
            let mut o = drawn();
            assert!(o.picture(upright) && o.picture(upright));
            assert!(!o.picture(other), "{other:?}");
        }
        assert!(!drawn().picture(None), "never the device's screen");
    }
}
