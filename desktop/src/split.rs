//! The stage split (#603): a data view opened beside the live device. Logs, Network, Storage,
//! Processes and Resources are too dense for the panel's 340 points, so opening one (from its
//! button in the panel, the View menu, its ⌘⌥ shortcut, or the stage toolbar's Logs button)
//! splits the stage: the device keeps streaming in its part, the view takes the rest, and a
//! draggable divider sits between them.
//!
//! - **Tabs:** several views can be open at once, as tabs over the view's part. Closing the last
//!   one gives the stage back to the device alone.
//! - **Ratio:** the device takes [`DEFAULT_RATIO`] of the stage at first; dragging the divider
//!   moves it (kept between [`MIN_RATIO`] and [`MAX_RATIO`], and leaving the device
//!   [`DEVICE_MIN`] and the view [`VIEW_MIN`] points), a double-click puts the default back.
//! - **Orientation:** side by side or stacked. [`Orientation::Auto`] picks the one that draws the
//!   device larger in the stage's shape ([`axis`]): a phone in a wide stage goes beside, a
//!   landscape tablet in a tall one stacks. The tab bar's button picks one for good.
//! - **Per window:** the main window's split ([`crate::settings::Settings::split`]) and each
//!   pop-out's ([`crate::settings::Settings::popout_splits`], by device) are separate, and each
//!   is saved: tabs, the view in front, the ratio and the orientation.
//!
//! The device's part is the same screen element the stage always draws, only smaller: no frame is
//! copied or drawn twice, and an Android stream keeps the width it connected with. A view loads
//! its data when it comes to the front ([`Host::showing`]), not while it waits behind another tab.
//!
//! Everything here is generic over the window's state ([`Host`]), so the main window and the
//! pop-outs share the model, the layout and the handlers.

use rune::tok::{self, Theme, radius, type_};
use rune::{Cursor, Drag, El, Icon, Phase, ScrollSpec, Tx, col, el, icon, row, text};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::debug::Tab;
use crate::icons;

/// A view the split can show.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum View {
    Logs,
    Network,
    Storage,
    Processes,
    /// Host and device resources ([`crate::resources`]): the main window's only.
    Resources,
}

impl View {
    pub const ALL: [View; 5] = [View::Logs, View::Network, View::Storage, View::Processes, View::Resources];

    /// The views about one device, which a pop-out offers too.
    pub const DEVICE: [View; 4] = [View::Logs, View::Network, View::Storage, View::Processes];

    /// Its name in the settings and in element keys.
    pub fn id(self) -> &'static str {
        match self {
            View::Logs => "logs",
            View::Network => "network",
            View::Storage => "storage",
            View::Processes => "processes",
            View::Resources => "resources",
        }
    }

    pub fn named(name: &str) -> Option<View> {
        View::ALL.into_iter().find(|v| v.id() == name)
    }

    pub fn label(self) -> &'static str {
        match self {
            View::Logs => "Logs",
            View::Network => "Network",
            View::Storage => "Storage",
            View::Processes => "Processes",
            View::Resources => "Resources",
        }
    }

    pub fn icon(self) -> &'static Icon {
        match self {
            View::Logs => &icons::TERMINAL,
            View::Network => &icons::GLOBE,
            View::Storage => &icons::FOLDER,
            View::Processes => &icons::CPU,
            View::Resources => &icons::GAUGE,
        }
    }

    /// The key of its ⌘⌥ chord: L, N, D (data), P and R.
    pub fn key(self) -> char {
        match self {
            View::Logs => 'l',
            View::Network => 'n',
            View::Storage => 'd',
            View::Processes => 'p',
            View::Resources => 'r',
        }
    }

    /// `⌘⌥L`.
    pub fn shortcut(self) -> String {
        format!("⌘⌥{}", self.key().to_ascii_uppercase())
    }

    /// The debug panel's listing it shows ([`crate::debug::Debug::reload`]); Resources has its own.
    pub fn tab(self) -> Option<Tab> {
        match self {
            View::Logs => Some(Tab::Logs),
            View::Network => Some(Tab::Network),
            View::Storage => Some(Tab::Storage),
            View::Processes => Some(Tab::Processes),
            View::Resources => None,
        }
    }

    /// The view that shows a debug tab's listing.
    pub fn for_tab(tab: Tab) -> Option<View> {
        View::ALL.into_iter().find(|v| v.tab() == Some(tab))
    }

    /// What its buttons and menu items say: "Logs beside the device (⌘⌥L)".
    pub fn help(self) -> String {
        format!("{} beside the device ({})", self.label(), self.shortcut())
    }
}

impl Serialize for View {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.id())
    }
}

/// Side by side or stacked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Orientation {
    /// Whichever draws the device larger in the stage ([`axis`]).
    #[default]
    Auto,
    Beside,
    Stacked,
}

impl Orientation {
    fn id(self) -> &'static str {
        match self {
            Orientation::Auto => "auto",
            Orientation::Beside => "beside",
            Orientation::Stacked => "stacked",
        }
    }
}

impl Serialize for Orientation {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.id())
    }
}

/// How the split lies now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    /// The device on the left, the view on the right.
    Beside,
    /// The device above, the view below.
    Stacked,
}

/// The device's share of the split before anyone drags the divider.
pub const DEFAULT_RATIO: f32 = 0.4;
/// The device's share is kept between these.
pub const MIN_RATIO: f32 = 0.15;
pub const MAX_RATIO: f32 = 0.85;
/// The least the device and the view keep along the split, in points, where the stage is long
/// enough for both.
pub const DEVICE_MIN: f32 = 140.0;
pub const VIEW_MIN: f32 = 240.0;
/// The divider's grab strip; its middle is a hairline.
pub const DIVIDER: f32 = 9.0;

/// A window's split, as the settings keep it. Unknown names in a file (a view a later build
/// adds) are dropped, never a reason to call the file corrupt.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    /// The views open, in tab order.
    #[serde(deserialize_with = "lenient_views")]
    pub tabs: Vec<View>,
    /// The one in front.
    #[serde(deserialize_with = "lenient_view")]
    pub active: Option<View>,
    /// The device's share of the split; 0 (unset) is [`DEFAULT_RATIO`].
    #[serde(deserialize_with = "lenient_ratio")]
    pub ratio: f32,
    #[serde(deserialize_with = "lenient_orientation")]
    pub orientation: Orientation,
}

fn lenient_views<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<View>, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(v.as_array().map(|a| a.iter().filter_map(|n| n.as_str().and_then(View::named)).collect()).unwrap_or_default())
}

fn lenient_view<'de, D: Deserializer<'de>>(d: D) -> Result<Option<View>, D::Error> {
    Ok(serde_json::Value::deserialize(d)?.as_str().and_then(View::named))
}

fn lenient_ratio<'de, D: Deserializer<'de>>(d: D) -> Result<f32, D::Error> {
    Ok(serde_json::Value::deserialize(d)?.as_f64().map_or(0.0, |r| r as f32))
}

fn lenient_orientation<'de, D: Deserializer<'de>>(d: D) -> Result<Orientation, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok([Orientation::Beside, Orientation::Stacked].into_iter().find(|o| v.as_str() == Some(o.id())).unwrap_or_default())
}

impl Prefs {
    /// Whether the stage is split.
    pub fn is_open(&self) -> bool {
        !self.tabs.is_empty()
    }

    /// The view in front: the active one, else the first tab.
    pub fn shown(&self) -> Option<View> {
        self.active.filter(|v| self.tabs.contains(v)).or_else(|| self.tabs.first().copied())
    }

    /// The device's share: the saved one in range, or the default.
    pub fn ratio(&self) -> f32 {
        if self.ratio.is_finite() && self.ratio > 0.0 { self.ratio.clamp(MIN_RATIO, MAX_RATIO) } else { DEFAULT_RATIO }
    }

    /// Opens `view` (a new tab at the end) and brings it to the front.
    pub fn open(&mut self, view: View) {
        if !self.tabs.contains(&view) {
            self.tabs.push(view);
        }
        self.active = Some(view);
    }

    /// Closes `view`'s tab. The tab after it (or before it, at the end) comes to the front if it
    /// was in front; closing the last tab closes the split.
    pub fn close(&mut self, view: View) {
        let Some(i) = self.tabs.iter().position(|v| *v == view) else { return };
        let front = self.shown() == Some(view);
        self.tabs.remove(i);
        if front {
            self.active = self.tabs.get(i).or_else(|| self.tabs.last()).copied();
        }
        if self.tabs.is_empty() {
            self.active = None;
        }
    }

    /// Hides `view` when it's in front, else opens it or brings it there.
    pub fn toggle(&mut self, view: View) {
        if self.shown() == Some(view) { self.close(view) } else { self.open(view) }
    }

    /// Brings loaded settings into line with what this window offers: no repeats, no views it
    /// doesn't have, an active view that is open, a ratio in range (0 for the default).
    pub fn sanitize(&mut self, offered: &[View]) {
        let mut seen = Vec::new();
        self.tabs.retain(|v| {
            offered.contains(v) && !seen.contains(v) && {
                seen.push(*v);
                true
            }
        });
        self.active = self.shown();
        if !(self.ratio.is_finite() && self.ratio > 0.0) {
            self.ratio = 0.0;
        } else {
            self.ratio = self.ratio.clamp(MIN_RATIO, MAX_RATIO);
        }
    }
}

/// How the split lies for `orientation` in a stage `area` points (width, height), for a device
/// screen `aspect` wide (width over height) taking `ratio` of it. `Auto` compares the device's
/// fitted height in each arrangement and goes beside on a tie (and before the stage is laid out).
pub fn axis(orientation: Orientation, area: (f32, f32), aspect: f32, ratio: f32) -> Axis {
    match orientation {
        Orientation::Beside => return Axis::Beside,
        Orientation::Stacked => return Axis::Stacked,
        Orientation::Auto => {}
    }
    let (w, h) = area;
    if w <= 0.0 || h <= 0.0 {
        return Axis::Beside;
    }
    let aspect = if aspect.is_finite() && aspect > 0.0 { aspect } else { 0.5 };
    let r = clamp_ratio(ratio, w).min(clamp_ratio(ratio, h));
    let beside = (r * w / aspect).min(h);
    let stacked = (w / aspect).min(r * h);
    if stacked > beside + 0.5 { Axis::Stacked } else { Axis::Beside }
}

/// `ratio` as the device's share of a split `total` points long: in [`MIN_RATIO`]..[`MAX_RATIO`]
/// (a ratio that isn't a number, or 0, is the default), then, where `total` has room for both,
/// leaving the device [`DEVICE_MIN`] and the view [`VIEW_MIN`] beside the divider.
pub fn clamp_ratio(ratio: f32, total: f32) -> f32 {
    let r = if ratio.is_finite() && ratio > 0.0 { ratio.clamp(MIN_RATIO, MAX_RATIO) } else { DEFAULT_RATIO };
    if !(total.is_finite() && total > DEVICE_MIN + VIEW_MIN + DIVIDER) {
        return r;
    }
    let (lo, hi) = (DEVICE_MIN / total, (total - DIVIDER - VIEW_MIN) / total);
    r.clamp(lo, hi)
}

/// The window's own split state, which isn't saved: the stage body's size, from its layout.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Live {
    pub area: (f32, f32),
}

/// A window with a split: the main window ([`crate::State`]) and each pop-out
/// ([`crate::popout::Window`]).
pub trait Host: 'static {
    fn split(&mut self) -> &mut Prefs;
    fn split_live(&self) -> Live;
    fn set_split_live(&mut self, live: Live);
    /// The device screen's width over its height.
    fn device_aspect(&self) -> f32;
    /// The views this window offers.
    fn offers(&self) -> &'static [View];
    /// What's in front changed to `view` (`None`: the split closed): load what it shows.
    fn showing(&mut self, view: Option<View>);
}

/// Changes the split with `f`, and tells the window when the view in front changed.
fn change<S: Host>(s: &mut S, f: impl FnOnce(&mut Prefs)) {
    let before = s.split().shown();
    f(s.split());
    let after = s.split().shown();
    if before != after {
        s.showing(after);
    }
}

/// Opens `view` in the split and brings it to the front.
pub fn open<S: Host>(s: &mut S, view: View) {
    if s.offers().contains(&view) {
        change(s, |p| p.open(view));
    }
}

/// Closes `view`'s tab; the last one closes the split.
pub fn close<S: Host>(s: &mut S, view: View) {
    change(s, |p| p.close(view));
}

/// ⌘⌥L and the other views' chords, buttons and menu items: hides `view` when it's in front,
/// else opens it or brings it there.
pub fn toggle<S: Host>(s: &mut S, view: View) {
    if s.offers().contains(&view) {
        change(s, |p| p.toggle(view));
    }
}

/// How the split lies now in `s`'s window.
pub fn axis_of<S: Host>(s: &mut S) -> Axis {
    let (live, aspect) = (s.split_live(), s.device_aspect());
    let p = s.split();
    axis(p.orientation, live.area, aspect, p.ratio())
}

/// The tab bar's orientation button: the other arrangement, kept from now on.
pub fn flip<S: Host>(s: &mut S) {
    let next = match axis_of(s) {
        Axis::Beside => Orientation::Stacked,
        Axis::Stacked => Orientation::Beside,
    };
    s.split().orientation = next;
}

/// Notes the stage body's content size from its layout rect (`pad` is its padding: left plus
/// right, top plus bottom).
pub fn note_area<S: Host>(s: &mut S, r: [f32; 4], pad: (f32, f32)) {
    let area = ((r[2] - pad.0).max(0.0), (r[3] - pad.1).max(0.0));
    if s.split_live().area != area {
        s.set_split_live(Live { area });
    }
}

// ----- view -------------------------------------------------------------------------------------

/// The stage with the split open: `device` (the stage's device element, whatever it shows) in
/// its share, the divider, and `pane` (the tabs and the view in front) in the rest.
pub fn stage<S: Host>(p: &Prefs, live: Live, aspect: f32, device: El, pane: El, t: Theme) -> El {
    let axis = axis(p.orientation, live.area, aspect, p.ratio());
    let total = match axis {
        Axis::Beside => live.area.0,
        Axis::Stacked => live.area.1,
    };
    let r = clamp_ratio(p.ratio(), total);
    let device = col().key("split-device").center().min_w(0.0).min_h(0.0).child(device);
    let pane = pane.grow(1.0).min_w(0.0).min_h(0.0);
    let (container, device) = match axis {
        Axis::Beside => (row().key("split").w_full().grow(1.0).min_h(0.0), device.w_frac(r).h_full()),
        Axis::Stacked => (col().key("split").w_full().grow(1.0).min_h(0.0), device.h_frac(r).w_full()),
    };
    container
        .label(match axis {
            Axis::Beside => "beside",
            Axis::Stacked => "stacked",
        })
        .child(device)
        .child(divider::<S>(axis, t))
        .child(pane)
}

/// The divider: a strip with a hairline in its middle. Dragging moves the device's share
/// (cancelling puts it back), a double-click puts the default back.
fn divider<S: Host>(axis: Axis, t: Theme) -> El {
    let (strip, line, cursor) = match axis {
        Axis::Beside => (row().w(DIVIDER).h_full(), el().w(1.0).h_full(), Cursor::ResizeEw),
        Axis::Stacked => (col().h(DIVIDER).w_full(), el().h(1.0).w_full(), Cursor::ResizeNs),
    };
    strip
        .key("split-divider")
        .role("separator")
        .label("Resize the split")
        .center()
        .cursor(cursor)
        .child(line.key("split-line").fill(t.separator))
        .on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
            let live = s.split_live();
            let axis = axis_of(s);
            let total = match axis {
                Axis::Beside => live.area.0,
                Axis::Stacked => live.area.1,
            };
            let p = s.split();
            if d.phase == Phase::Down {
                d.data = clamp_ratio(p.ratio(), total);
                return;
            }
            let travel = match axis {
                Axis::Beside => d.dx,
                Axis::Stacked => d.dy,
            };
            // A double-click that didn't drag: the default.
            if d.clicks >= 2 && travel.abs() < 4.0 {
                if d.phase == Phase::Up {
                    p.ratio = 0.0;
                    tx.request_poll();
                }
                return;
            }
            if total <= 0.0 {
                return;
            }
            let want = if d.cancelled() { d.data } else { d.data + travel / total };
            // Past the start: the least, not "unset" (which clamp_ratio reads as the default).
            p.ratio = clamp_ratio(want.max(f32::EPSILON), total);
            tx.request_poll();
        })
}

/// The split's own pane: its tab bar (`trailing` before the orientation button: a reload, a busy
/// mark) over `body`, the view in front, which scrolls.
pub fn pane<S: Host>(p: &Prefs, axis: Axis, trailing: Vec<El>, body: El, t: Theme) -> El {
    col()
        .key("split-pane")
        .h_full()
        .padding(10.0)
        .gap(8.0)
        .radius(radius::MD)
        .fill(crate::panes::pane_fill(t))
        .child(tabs::<S>(p, axis, trailing, t))
        .child(col().key("split-body").w_full().child(body).scroll(ScrollSpec { stick_bottom: false }).shrink().grow(1.0).min_h(0.0))
}

/// The tab bar: a tab per open view (its icon, name and close button), then `trailing`, then the
/// orientation button.
fn tabs<S: Host>(p: &Prefs, axis: Axis, trailing: Vec<El>, t: Theme) -> El {
    let shown = p.shown();
    let mut bar = row().key("split-tabs").w_full().gap(4.0).center_y();
    for &view in &p.tabs {
        let on = shown == Some(view);
        let close = row()
            .key(format!("split-close-{}", view.id()))
            .role("button")
            .label(format!("Close {}", view.label()))
            .size(18.0, 18.0)
            .center()
            .radius(radius::SM)
            .hover(t.hover)
            .on_press(move |s: &mut S| self::close(s, view))
            .child(icon(&icons::CLOSE, 11.0).color(t.text_secondary));
        bar = bar.child(
            row()
                .key(format!("split-tab-{}", view.id()))
                .role("tab")
                .label(view.label())
                .help(view.help())
                .checked(on)
                .h(26.0)
                .pl(8.0)
                .pr(4.0)
                .gap(6.0)
                .center_y()
                // Many tabs in a narrow split (a pop-out) give up their names first, never
                // their close buttons.
                .shrink()
                .min_w(0.0)
                .radius(radius::SM)
                .fill(if on { tok::accent(0, true) } else { t.control_off })
                .on_press(move |s: &mut S| open(s, view))
                .child(icon(view.icon(), 14.0).color(t.text))
                .child(text(view.label()).font(type_::LABEL).color(t.text).truncate().shrink().min_w(0.0))
                .child(close),
        );
    }
    let (glyph, label) = match axis {
        Axis::Beside => (&icons::SPLIT_STACKED, "Stack the view under the device"),
        Axis::Stacked => (&icons::SPLIT_BESIDE, "Put the view beside the device"),
    };
    let orientation = crate::view::toggle_button("split-orientation", glyph, label, false, None, t).on_press(|s: &mut S| flip(s));
    bar.child(el().grow(1.0)).children(trailing).child(orientation)
}

/// What a data view says with no running device to show it for.
pub fn no_device(view: View, why: &str, t: Theme) -> El {
    col()
        .key("split-no-device")
        .w_full()
        .padding(8.0)
        .gap(6.0)
        .child(text(view.label().to_uppercase()).font(type_::SECTION).color(t.text_secondary))
        .child(text(why.to_owned()).font(type_::BODY).color(t.text_secondary).wrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_open_close_and_the_last_close_ends_the_split() {
        let mut p = Prefs::default();
        assert!(!p.is_open() && p.shown().is_none());
        p.open(View::Logs);
        p.open(View::Network);
        p.open(View::Storage);
        assert_eq!(p.tabs, [View::Logs, View::Network, View::Storage]);
        assert_eq!(p.shown(), Some(View::Storage), "the last opened is in front");
        p.open(View::Logs);
        assert_eq!(p.tabs.len(), 3, "opening an open view brings it to the front, no second tab");
        assert_eq!(p.shown(), Some(View::Logs));
        // Closing the front tab brings the next one forward (or the one before, at the end).
        p.close(View::Logs);
        assert_eq!(p.shown(), Some(View::Network));
        p.close(View::Storage);
        assert_eq!(p.shown(), Some(View::Network), "closing a tab behind leaves the front alone");
        p.close(View::Network);
        assert!(!p.is_open() && p.active.is_none(), "the last close ends the split");
        // Toggle: in front closes, behind comes forward, closed opens.
        p.toggle(View::Processes);
        p.toggle(View::Logs);
        assert_eq!((p.tabs.clone(), p.shown()), (vec![View::Processes, View::Logs], Some(View::Logs)));
        p.toggle(View::Processes);
        assert_eq!(p.shown(), Some(View::Processes));
        p.toggle(View::Processes);
        assert_eq!((p.tabs.clone(), p.shown()), (vec![View::Logs], Some(View::Logs)));
    }

    #[test]
    fn the_ratio_stays_in_range_and_leaves_both_room() {
        assert_eq!(clamp_ratio(0.0, 600.0), DEFAULT_RATIO);
        assert_eq!(clamp_ratio(f32::NAN, 600.0), DEFAULT_RATIO);
        assert_eq!(clamp_ratio(0.01, 0.0), MIN_RATIO, "the range alone before the stage is laid out");
        assert_eq!(clamp_ratio(0.99, 0.0), MAX_RATIO);
        // A 600-point split: the view keeps VIEW_MIN beside the divider, the device DEVICE_MIN.
        assert_eq!(clamp_ratio(0.85, 600.0), (600.0 - DIVIDER - VIEW_MIN) / 600.0);
        assert_eq!(clamp_ratio(0.15, 600.0), DEVICE_MIN / 600.0);
        assert_eq!(clamp_ratio(0.5, 600.0), 0.5);
        // Too short for both: the range only.
        assert_eq!(clamp_ratio(0.85, 300.0), MAX_RATIO);
        let p = Prefs { ratio: 7.0, ..Prefs::default() };
        assert_eq!(p.ratio(), MAX_RATIO);
    }

    #[test]
    fn auto_lays_the_split_out_by_the_stage_and_device_shape() {
        // A phone in the default window's stage (wider than the phone needs): beside.
        assert_eq!(axis(Orientation::Auto, (628.0, 800.0), 1206.0 / 2622.0, DEFAULT_RATIO), Axis::Beside);
        // A landscape tablet in the same stage: stacked draws it larger.
        assert_eq!(axis(Orientation::Auto, (628.0, 800.0), 2560.0 / 1600.0, DEFAULT_RATIO), Axis::Stacked);
        // A phone in a short, wide stage: beside.
        assert_eq!(axis(Orientation::Auto, (1200.0, 500.0), 0.46, DEFAULT_RATIO), Axis::Beside);
        // A TV in a tall stage: stacked.
        assert_eq!(axis(Orientation::Auto, (700.0, 1000.0), 16.0 / 9.0, DEFAULT_RATIO), Axis::Stacked);
        // Not laid out yet: beside. A choice is kept whatever the shape.
        assert_eq!(axis(Orientation::Auto, (0.0, 0.0), 0.46, DEFAULT_RATIO), Axis::Beside);
        assert_eq!(axis(Orientation::Stacked, (1200.0, 500.0), 0.46, DEFAULT_RATIO), Axis::Stacked);
        assert_eq!(axis(Orientation::Beside, (700.0, 1000.0), 16.0 / 9.0, DEFAULT_RATIO), Axis::Beside);
    }

    #[test]
    fn prefs_persist_and_unknown_names_are_dropped() {
        let p = Prefs {
            tabs: vec![View::Logs, View::Resources],
            active: Some(View::Resources),
            ratio: 0.55,
            orientation: Orientation::Stacked,
        };
        let json = serde_json::to_string(&p).expect("json");
        assert_eq!(json, r#"{"tabs":["logs","resources"],"active":"resources","ratio":0.55,"orientation":"stacked"}"#);
        assert_eq!(serde_json::from_str::<Prefs>(&json).expect("round trip"), p);
        let odd: Prefs = serde_json::from_str(
            r#"{"tabs":["logs","later-view",3,"logs"],"active":"later-view","ratio":"wide","orientation":"diagonal"}"#,
        )
        .expect("lenient");
        assert_eq!(
            (odd.tabs.clone(), odd.active, odd.ratio, odd.orientation),
            (vec![View::Logs, View::Logs], None, 0.0, Orientation::Auto)
        );
        let mut odd = odd;
        odd.sanitize(&View::DEVICE);
        assert_eq!((odd.tabs, odd.active), (vec![View::Logs], Some(View::Logs)), "no repeats, the front is open");
        let mut popout = Prefs { tabs: vec![View::Resources, View::Network], ..Prefs::default() };
        popout.sanitize(&View::DEVICE);
        assert_eq!(popout.tabs, [View::Network], "a pop-out has no Resources");
        assert_eq!(serde_json::from_str::<Prefs>("{}").expect("empty"), Prefs::default());
    }

    /// The main window with the split: laid out, pressed, dragged, as the app runs it.
    mod window {
        use super::super::*;
        use crate::State;
        use rune::{Env, Key, KeyEvent, Mods, Runtime};

        fn runtime(scene: fn(&mut State), size: (f32, f32)) -> Runtime<State> {
            let mut s = crate::init();
            scene(&mut s);
            let mut rt = Runtime::new(s, crate::view::view, size, Env::new(true, 2.0));
            rt.poll = Some(crate::poll);
            rt.on_key = Some(crate::on_key);
            settle(&mut rt);
            rt
        }

        fn settle(rt: &mut Runtime<State>) {
            for _ in 0..60 {
                rt.frame(1.0 / 60.0);
            }
        }

        fn at(rt: &Runtime<State>, key: &str) -> [f32; 4] {
            rt.elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some(key))
                .map(|e| e.target)
                .unwrap_or_else(|| panic!("{key} is on screen"))
        }

        fn press(rt: &mut Runtime<State>, key: &str) {
            let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is on screen"));
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            settle(rt);
        }

        fn cmd_alt(c: char) -> KeyEvent {
            KeyEvent { key: Key::Command(c), mods: Mods { cmd: true, alt: true, ..Mods::default() } }
        }

        fn with_logs(s: &mut State) {
            crate::demo(s);
            s.prefs.current.split.open(View::Logs);
        }

        /// Side by side: the device on the left at about 40% of the split, the divider, the view
        /// on the right; the device's screen is the stage's own element, smaller, still drawn.
        #[test]
        fn beside_the_device_takes_its_share_on_the_left() {
            let rt = runtime(with_logs, (1240.0, 870.0));
            let (split, device, pane, divider) =
                (at(&rt, "split"), at(&rt, "split-device"), at(&rt, "split-pane"), at(&rt, "split-divider"));
            assert!(
                device[0] + device[2] <= divider[0] + 0.5 && divider[0] + divider[2] <= pane[0] + 0.5,
                "{device:?} {divider:?} {pane:?}"
            );
            assert!((device[2] / split[2] - DEFAULT_RATIO).abs() < 0.01, "about 40%: {device:?} of {split:?}");
            assert!((device[1] - pane[1]).abs() < 0.5 && (device[3] - pane[3]).abs() < 0.5, "the same height");
            let screen = at(&rt, "device-screen");
            assert!(screen[0] >= device[0] - 0.5 && screen[0] + screen[2] <= device[0] + device[2] + 0.5, "the screen is in its share");
            assert!(rt.presented("device-screen").is_some(), "and still drawn");
            assert_eq!(rt.elements().into_iter().filter(|e| e.key.as_deref() == Some("device-screen")).count(), 1, "drawn once");
            assert!(rt.state.split.area.0 > 0.0, "the stage's size is known");
        }

        /// Stacked: the device above at its share of the height, the view below.
        #[test]
        fn stacked_the_device_is_above_the_view() {
            fn stacked(s: &mut State) {
                with_logs(s);
                s.prefs.current.split.orientation = Orientation::Stacked;
            }
            let rt = runtime(stacked, (1240.0, 870.0));
            let (split, device, pane) = (at(&rt, "split"), at(&rt, "split-device"), at(&rt, "split-pane"));
            assert!(device[1] + device[3] <= pane[1] + 0.5, "{device:?} above {pane:?}");
            assert!((device[3] / split[3] - DEFAULT_RATIO).abs() < 0.01, "{device:?} of {split:?}");
            assert!((device[2] - pane[2]).abs() < 0.5, "the same width");
        }

        /// Auto stacks a landscape tablet on its own; the orientation button flips it for good.
        #[test]
        fn auto_stacks_a_landscape_tablet_and_the_button_flips_it() {
            let mut rt = runtime(crate::split_tablet_scene, (1240.0, 870.0));
            let (device, pane) = (at(&rt, "split-device"), at(&rt, "split-pane"));
            assert!(device[1] + device[3] <= pane[1] + 0.5, "stacked: {device:?} {pane:?}");
            press(&mut rt, "split-orientation");
            assert_eq!(rt.state.prefs.current.split.orientation, Orientation::Beside);
            let (device, pane) = (at(&rt, "split-device"), at(&rt, "split-pane"));
            assert!(device[0] + device[2] <= pane[0] + 0.5, "beside now: {device:?} {pane:?}");
            press(&mut rt, "split-orientation");
            assert_eq!(rt.state.prefs.current.split.orientation, Orientation::Stacked);
        }

        /// The divider drags the device's share, stops where the view would get too narrow, and a
        /// double-click puts the default back.
        #[test]
        fn the_divider_drags_and_is_clamped() {
            let mut rt = runtime(with_logs, (1240.0, 870.0));
            let total = rt.state.split.area.0;
            let (x, y) = rt.find("split-divider").unwrap();
            rt.pointer_down(x, y);
            rt.pointer_move(x + 30.0, y);
            rt.pointer_move(x + 60.0, y);
            rt.pointer_up(x + 60.0, y);
            settle(&mut rt);
            let r = rt.state.prefs.current.split.ratio;
            assert!((r - (DEFAULT_RATIO + 60.0 / total)).abs() < 0.002, "{r}");
            let device = at(&rt, "split-device");
            assert!((device[2] / at(&rt, "split")[2] - r).abs() < 0.01, "the layout follows");
            // Far right: the view keeps VIEW_MIN.
            let (x, y) = rt.find("split-divider").unwrap();
            rt.pointer_down(x, y);
            rt.pointer_move(x + 2000.0, y);
            rt.pointer_up(x + 2000.0, y);
            settle(&mut rt);
            assert_eq!(rt.state.prefs.current.split.ratio, clamp_ratio(1.0, total));
            assert!(at(&rt, "split-pane")[2] >= VIEW_MIN - 0.5, "the view keeps its minimum");
            // Far left: the device keeps DEVICE_MIN.
            let (x, y) = rt.find("split-divider").unwrap();
            rt.pointer_down(x, y);
            rt.pointer_move(x - 500.0, y);
            rt.pointer_up(x - 500.0, y);
            settle(&mut rt);
            assert_eq!(rt.state.prefs.current.split.ratio, clamp_ratio(0.0001, total));
            assert!(at(&rt, "split-device")[2] >= DEVICE_MIN - 0.5);
            // A double-click: the default.
            let (x, y) = rt.find("split-divider").unwrap();
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            settle(&mut rt);
            assert!((rt.state.prefs.current.split.ratio() - DEFAULT_RATIO).abs() < 1e-4);
        }

        /// Shortcuts open views as tabs; a tab's press brings it forward; closing tabs one by one
        /// ends with the stage the device's alone, at the size it had before the split.
        #[test]
        fn tabs_open_and_close_and_the_last_close_gives_the_stage_back() {
            let mut rt = runtime(crate::demo, (1240.0, 870.0));
            let alone = at(&rt, "device-screen");
            assert!(rt.find("split").is_none());
            rt.key(cmd_alt('l'));
            rt.key(cmd_alt('n'));
            rt.key(cmd_alt('d'));
            settle(&mut rt);
            assert_eq!(rt.state.prefs.current.split.tabs, [View::Logs, View::Network, View::Storage]);
            assert_eq!(rt.state.prefs.current.split.shown(), Some(View::Storage));
            assert_eq!(rt.state.debug.tab, Tab::Storage, "the listing for the view in front");
            assert!(rt.find("container-0").is_some(), "Storage's rows");
            assert!(at(&rt, "device-screen")[2] < alone[2], "the device is smaller beside it");
            press(&mut rt, "split-tab-logs");
            assert_eq!(rt.state.prefs.current.split.shown(), Some(View::Logs));
            assert!(rt.find("log-0").is_some() && rt.find("container-0").is_none());
            // ⌘⌥L again closes it while it's in front; the next tab comes forward.
            rt.key(cmd_alt('l'));
            settle(&mut rt);
            assert_eq!(rt.state.prefs.current.split.shown(), Some(View::Network));
            press(&mut rt, "split-close-network");
            press(&mut rt, "split-close-storage");
            assert!(rt.find("split").is_none() && !rt.state.prefs.current.split.is_open(), "the last close ends the split");
            assert_eq!(at(&rt, "device-screen"), alone, "the device has the stage again");
            assert_eq!(rt.state.debug.tab, Tab::Device);
        }

        /// The stage toolbar's Logs button opens the log beside the device and closes it.
        #[test]
        fn the_toolbar_button_toggles_the_log() {
            let mut rt = runtime(crate::demo, (1240.0, 870.0));
            press(&mut rt, "split-button");
            assert_eq!(rt.state.prefs.current.split.shown(), Some(View::Logs));
            assert!(rt.find("split-pane").is_some());
            press(&mut rt, "split-button");
            assert!(!rt.state.prefs.current.split.is_open());
            assert!(rt.state.actions.is_empty(), "{:?}", rt.state.actions);
        }

        /// A data view with no running device on the stage says why; Resources needs none.
        #[test]
        fn a_view_with_no_device_says_why() {
            fn shut_down(s: &mut State) {
                crate::panes::panel_empty_scene(s);
                s.prefs.current.split.open(View::Processes);
            }
            let mut rt = runtime(shut_down, (1240.0, 870.0));
            assert!(rt.find("split-no-device").is_some() && rt.find("process-0").is_none());
            rt.key(cmd_alt('r'));
            settle(&mut rt);
            assert!(rt.find("resources-panel").is_some() && rt.find("split-no-device").is_none());
        }

        /// The split is the window's: saved with its settings, and back from them as it was.
        #[test]
        fn the_split_persists_with_the_window() {
            let mut rt = runtime(crate::demo, (1240.0, 870.0));
            rt.key(cmd_alt('p'));
            rt.key(cmd_alt('l'));
            settle(&mut rt);
            press(&mut rt, "split-orientation");
            rt.update(|s, _| s.prefs.current.split.ratio = 0.55);
            let saved = rt.state.prefs.current.clone();
            let text = serde_json::to_string(&saved).expect("json");
            let read = crate::settings::parse(&text).expect("parses");
            assert_eq!(read.split, saved.split);
            assert_eq!(read.split.tabs, [View::Processes, View::Logs]);
            assert_eq!(read.split.orientation, Orientation::Stacked);
            let mut s = crate::init();
            crate::panes::restore(&mut s, crate::settings::Store::memory(read));
            assert_eq!(s.prefs.current.split, saved.split);
            assert_eq!(s.debug.tab, Tab::Logs, "the view in front loads first");
        }
    }
}
