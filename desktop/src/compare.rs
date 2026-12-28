//! Compare (#2499; AutoMobile's `TwoDeviceCompareView`): two devices side by side, or a device
//! and a reference image, with a diff overlay and a mismatch score.
//!
//! A pane's menu has Compare… (the main window's, [`crate::split_view::Host::compare`]): the
//! pane's device on the left, and on the right another device on the stage, else the reference.
//! The sheet shows the left screen, the right one and the diff: the left screen dimmed to gray
//! with `sim_plan::diff::pixels`' regions over it, content in red and rendering noise in amber.
//! The score is [`PixelDiff::mismatch`], the share of pixels that differ, with the regions
//! counted beside it.
//!
//! - **Right side:** a chip per other device on the stage (only a device in a pane streams), and
//!   Reference once one is held. Hold as Reference keeps the left screen as it is now; a PNG
//!   dropped on the right panel is the reference too.
//! - **Sizes:** both frames are compared at the left frame's size, at most [`MAX_SIDE`] pixels
//!   on its long side; a right frame of another size is stretched to it and the score says so
//!   (two devices of different shapes compare their layouts loosely).
//! - **When:** the diff is computed on opening, on Refresh and when a side changes, on the
//!   window's thread at the capped size; it doesn't follow the screens live.
//!
//! The state is the main window's [`crate::split_view::SplitView::compare`]; the sheet is a
//! `WindowOverlay` row in [`crate::registry::VIEWS`].

use rune::tok::{self, Theme, radius, type_};
use rune::{Color, El, Pixels, SurfaceFit, Tx, col, el, row, text};
use sim_core::frame::Frame;
use sim_core::overlay as geo;
use sim_plan::diff::pixels::{self, Class, PixelDiff};

use crate::State;
use crate::split::PaneId;

/// The longest side, in pixels, frames are compared at: a phone's screen at about a third,
/// enough for a layout's differences and quick on the window's thread.
pub const MAX_SIDE: u32 = 800;

/// The most pixels a dropped PNG may have, read from its header before it is decoded: a large
/// tablet's screenshot is about 6 million, so this is room for any screen without letting an
/// oddly shaped file allocate gigabytes.
pub const MAX_REFERENCE_PIXELS: u64 = 40_000_000;

/// How far the left screen is dimmed under the diff's regions (0 black, 1 as it is).
const DIM: f32 = 0.45;
/// A content region's tint over the dimmed screen, and how much of it shows.
const CONTENT: [u8; 3] = [255, 59, 48];
const CONTENT_MIX: f32 = 0.65;
/// A noise region's tint (rendering noise: font hinting, GPU rounding).
const NOISE: [u8; 3] = [255, 204, 0];
const NOISE_MIX: f32 = 0.4;
/// Each panel's box, in points: the screen fitted into it.
const PANEL: (f32, f32) = (260.0, 440.0);

/// What the right side shows.
#[derive(Clone, Debug, PartialEq)]
pub enum Side {
    /// A device on the stage, by UDID.
    Device(String),
    /// The held reference image.
    Reference,
}

/// A reference image: the screen held, or a PNG dropped.
#[derive(Clone, Debug)]
pub struct Reference {
    pub name: String,
    pub frame: Frame,
}

/// A comparison's numbers.
#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    /// The size compared at.
    pub width: u32,
    pub height: u32,
    /// [`PixelDiff::mismatch`]: 0 to 1.
    pub mismatch: f64,
    pub differing: u64,
    pub compared: u64,
    /// Regions of content and of noise.
    pub content: usize,
    pub noise: usize,
    /// The right frame was another size and was stretched to the left's.
    pub stretched: bool,
}

impl Outcome {
    /// The score as the sheet says it: `Identical`, or `2.41% of pixels differ`.
    pub fn score(&self) -> String {
        if self.differing == 0 {
            return "Identical".into();
        }
        let pct = self.mismatch * 100.0;
        // Never 0.00% for a difference, never 100.00% for a partial one.
        let shown = if pct < 0.01 {
            "<0.01".to_owned()
        } else if pct > 99.99 && self.differing < self.compared {
            ">99.99".to_owned()
        } else {
            format!("{pct:.2}")
        };
        format!("{shown}% of pixels differ")
    }

    /// What the score is made of: the regions, and a stretch.
    pub fn detail(&self) -> String {
        let plural = |n: usize, one: &str| if n == 1 { format!("1 {one}") } else { format!("{n} {one}s") };
        let mut out = format!("{} of content, {} of noise", plural(self.content, "region"), plural(self.noise, "region"));
        out.push_str(&format!(" · {}x{}", self.width, self.height));
        if self.stretched {
            out.push_str(" · sizes differ: the right side stretched to the left's");
        }
        out
    }
}

/// What the sheet shows of the last comparison.
#[derive(Clone)]
pub struct Shown {
    pub left: Pixels,
    pub right: Pixels,
    pub diff: Pixels,
    pub outcome: Outcome,
}

/// The compare sheet's state, the main window's.
#[derive(Clone, Default)]
pub struct Compare {
    pub open: bool,
    /// The left device, by UDID.
    pub left: Option<String>,
    pub right: Option<Side>,
    pub reference: Option<Reference>,
    pub shown: Option<Shown>,
    /// Why there is nothing to show (a side off the stage, a PNG that didn't decode).
    pub error: Option<String>,
    /// A file is being dragged over the right panel.
    pub over_drop: bool,
}

// ----- pure logic ----------------------------------------------------------------------------------

/// `frame` resized to `w` x `h`, nearest pixel.
pub fn resize(frame: &Frame, w: u32, h: u32) -> Frame {
    if (frame.width, frame.height) == (w, h) {
        return frame.clone();
    }
    let (w, h) = (w.max(1), h.max(1));
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        let sy = (u64::from(y) * u64::from(frame.height) / u64::from(h)) as u32;
        for x in 0..w {
            let sx = (u64::from(x) * u64::from(frame.width) / u64::from(w)) as u32;
            let i = ((u64::from(sy) * u64::from(frame.width) + u64::from(sx)) * 4) as usize;
            rgba.extend_from_slice(&frame.rgba[i..i + 4]);
        }
    }
    Frame { width: w, height: h, rgba }
}

/// The size `(w, h)` is compared at: as it is, or its long side brought to `max_side`.
pub fn capped(w: u32, h: u32, max_side: u32) -> (u32, u32) {
    let long = w.max(h);
    if long <= max_side || long == 0 {
        return (w, h);
    }
    let scale = |v: u32| ((u64::from(v) * u64::from(max_side) + u64::from(long) / 2) / u64::from(long)) as u32;
    let scale = |v: u32| scale(v).max(1);
    (scale(w), scale(h))
}

/// Compares `a` (left) with `b` (right) at `a`'s capped size: the outcome, the frames as compared
/// and the diff overlay.
pub fn compare(a: &Frame, b: &Frame) -> Result<(Outcome, Frame, Frame, Frame), String> {
    if a.width == 0 || a.height == 0 || b.width == 0 || b.height == 0 {
        return Err("a side has no frame yet".into());
    }
    let (w, h) = capped(a.width, a.height, MAX_SIDE);
    let left = resize(a, w, h);
    let right = resize(b, w, h);
    let d = pixels::diff(&left, &right, &pixels::Options::default())?;
    let overlay = overlay(&left, &d);
    let content = d.content().count();
    let outcome = Outcome {
        width: w,
        height: h,
        mismatch: d.mismatch(),
        differing: d.differing,
        compared: d.compared,
        content,
        noise: d.regions.len() - content,
        stretched: u64::from(a.width) * u64::from(b.height) != u64::from(b.width) * u64::from(a.height),
    };
    Ok((outcome, left, right, overlay))
}

/// The diff overlay: `frame` dimmed to gray, each of `d`'s regions tinted over it (content red,
/// noise amber).
pub fn overlay(frame: &Frame, d: &PixelDiff) -> Frame {
    let mut rgba: Vec<u8> = frame
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| {
            let y = (0.299 * f32::from(p[0]) + 0.587 * f32::from(p[1]) + 0.114 * f32::from(p[2])) * DIM;
            let y = y.round() as u8;
            [y, y, y, 255]
        })
        .collect();
    let w = frame.width;
    for r in &d.regions {
        let (tint, mix) = match r.class {
            Class::Content => (CONTENT, CONTENT_MIX),
            Class::Noise => (NOISE, NOISE_MIX),
        };
        for y in r.y..(r.y + r.height).min(frame.height) {
            for x in r.x..(r.x + r.width).min(w) {
                let i = ((y * w + x) * 4) as usize;
                for c in 0..3 {
                    rgba[i + c] = (f32::from(rgba[i + c]) * (1.0 - mix) + f32::from(tint[c]) * mix).round() as u8;
                }
            }
        }
    }
    Frame { width: frame.width, height: frame.height, rgba }
}

// ----- the window's side ---------------------------------------------------------------------------

/// The devices the right side can show: every other device on the stage.
pub fn candidates(s: &State) -> Vec<String> {
    let left = s.split.compare.left.as_deref();
    let mut out: Vec<String> = Vec::new();
    for p in s.split.tree.panes() {
        if let Some(u) = p.device.as_deref()
            && Some(u) != left
            && !out.iter().any(|o| o == u)
        {
            out.push(u.to_owned());
        }
    }
    out
}

/// Opens the sheet on pane `id`'s device.
pub fn open(s: &mut State, id: PaneId) {
    let Some(left) = s.split.tree.pane(id).and_then(|p| p.device.clone()) else { return };
    let c = &mut s.split.compare;
    c.open = true;
    c.left = Some(left);
    c.error = None;
    let keep = match &c.right {
        Some(Side::Device(u)) => Some(u.clone()),
        _ => None,
    };
    let others = candidates(s);
    let right = match keep.filter(|u| others.contains(u)) {
        Some(u) => Some(Side::Device(u)),
        None => others.into_iter().next().map(Side::Device).or_else(|| s.split.compare.reference.as_ref().map(|_| Side::Reference)),
    };
    s.split.compare.right = right;
    refresh(s);
}

pub fn close(s: &mut State) {
    let c = &mut s.split.compare;
    c.open = false;
    c.shown = None;
    c.over_drop = false;
}

/// Shows `side` on the right and compares again.
pub fn set_right(s: &mut State, side: Side) {
    s.split.compare.right = Some(side);
    refresh(s);
}

/// Keeps the left screen as it is now as the reference, and shows it on the right.
pub fn hold_reference(s: &mut State) {
    let Some(left) = s.split.compare.left.clone() else { return };
    match frame_of(s, &left) {
        Ok(frame) => {
            let name = format!("{} (held)", crate::split_view::name_of(s, &left));
            s.split.compare.reference = Some(Reference { name, frame });
            set_right(s, Side::Reference);
        }
        Err(e) => fail(s, e),
    }
}

/// Shows `error` instead of the last comparison, so the sheet never keeps an old diff and score
/// beside a failure.
fn fail(s: &mut State, error: String) {
    let c = &mut s.split.compare;
    c.shown = None;
    c.error = Some(error);
}

/// A dropped PNG's bytes decoded, after its header's size is checked against
/// [`MAX_REFERENCE_PIXELS`].
pub fn decode_reference(png: &[u8]) -> Result<Frame, String> {
    let (w, h) = sim_core::frame::png_size(png).ok_or("not a PNG")?;
    let n = u64::from(w) * u64::from(h);
    if n > MAX_REFERENCE_PIXELS {
        return Err(format!("it is {w}x{h}, {n} pixels; a reference can have at most {MAX_REFERENCE_PIXELS}, so scale it down first"));
    }
    sim_core::frame::decode_png(png)
}

/// A PNG dropped on the right panel: the reference.
pub fn drop_reference(s: &mut State, path: &std::path::Path) {
    let read = std::fs::read(path).map_err(|e| e.to_string()).and_then(|png| decode_reference(&png));
    match read {
        Ok(frame) => {
            let name = path.file_name().map_or_else(|| "Reference".to_owned(), |n| n.to_string_lossy().into_owned());
            s.split.compare.reference = Some(Reference { name, frame });
            set_right(s, Side::Reference);
        }
        Err(e) => fail(s, format!("{} didn't open as a reference: {e}", path.display())),
    }
}

fn is_png(p: &std::path::Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("png"))
}

/// Compares the two sides as they are now.
pub fn refresh(s: &mut State) {
    let c = &s.split.compare;
    let (Some(left), Some(right)) = (c.left.clone(), c.right.clone()) else {
        fail(s, "Show another device in a pane, or hold this screen as a reference, to compare with".into());
        return;
    };
    let a = frame_of(s, &left);
    let b = match &right {
        Side::Device(u) => frame_of(s, u),
        Side::Reference => c.reference.as_ref().map(|r| r.frame.clone()).ok_or_else(|| "No reference held".to_owned()),
    };
    let done = a.and_then(|a| b.and_then(|b| compare(&a, &b)));
    match done {
        Ok((outcome, l, r, d)) => {
            let px = |f: Frame| Pixels::from_rgba(f.width, f.height, f.rgba);
            let c = &mut s.split.compare;
            c.shown = Some(Shown { left: px(l), right: px(r), diff: px(d), outcome });
            c.error = None;
        }
        Err(e) => fail(s, e),
    }
}

/// A device's screen now, upright: the window's own for the focused device, its side
/// connection's for another on the stage.
fn frame_of(s: &State, udid: &str) -> Result<Frame, String> {
    let not_shown = || format!("{} isn't on the stage: show it in a pane to compare it", crate::split_view::name_of(s, udid));
    let from_pixels = |p: &Pixels| p.with_rgba(|width, height, rgba| Frame { width, height, rgba: rgba.to_vec() });
    let (frame, turn) = if s.selected.as_deref() == Some(udid) {
        let f = match (&s.live, &s.screen) {
            (Some(live), _) => live.capture().ok(),
            (None, Some(sc)) => sc.capture(),
            (None, None) => from_pixels(&s.pixels),
        };
        (f, s.screen_rotation())
    } else {
        let p = s.split.side.iter().find(|p| p.info.udid == udid).ok_or_else(not_shown)?;
        let f = match (&p.live, &p.screen) {
            (Some(live), _) => live.capture().ok(),
            (None, Some(sc)) => sc.capture(),
            (None, None) => from_pixels(&p.pixels),
        };
        (f, p.turn)
    };
    let frame =
        frame.filter(|f| f.width > 0 && f.height > 0).ok_or_else(|| format!("{} has no frame yet", crate::split_view::name_of(s, udid)))?;
    Ok(geo::upright(frame, turn))
}

// ----- the sheet -----------------------------------------------------------------------------------

/// The compare sheet over the window, while open.
pub fn sheet(s: &State, t: Theme) -> Option<El> {
    let c = &s.split.compare;
    if !c.open {
        return None;
    }
    let left = c.left.as_deref()?;
    let left_name = crate::split_view::name_of(s, left);
    let right_name = match &c.right {
        Some(Side::Device(u)) => crate::split_view::name_of(s, u),
        Some(Side::Reference) => c.reference.as_ref().map_or_else(|| "Reference".into(), |r| r.name.clone()),
        None => "Nothing to compare with".into(),
    };
    let button = |key: &str, label: &str, on: bool| {
        row()
            .key(key.to_owned())
            .role("button")
            .label(label.to_owned())
            .h(24.0)
            .px(10.0)
            .center_y()
            .radius(radius::SM)
            .fill(if on { tok::accent(0, s.dark) } else { t.control_off })
            .hover(t.hover)
            .child(text(label.to_owned()).font(type_::LABEL).color(if on { Color::WHITE } else { t.text }))
    };
    // What the right side can show: the other devices on the stage, and the reference.
    let mut chips: Vec<El> = candidates(s)
        .into_iter()
        .map(|u| {
            let on = c.right == Some(Side::Device(u.clone()));
            let name = crate::split_view::name_of(s, &u);
            let side = Side::Device(u.clone());
            button(&format!("compare-with-{u}"), &name, on)
                .help(format!("Compare with {name}"))
                .on_press(move |s: &mut State| set_right(s, side.clone()))
        })
        .collect();
    if let Some(r) = &c.reference {
        let on = c.right == Some(Side::Reference);
        chips.push(
            button("compare-with-reference", "Reference", on)
                .help(format!("Compare with {}", r.name))
                .on_press(|s: &mut State| set_right(s, Side::Reference)),
        );
    }
    let picker = row()
        .key("compare-picker")
        .w_full()
        .gap(6.0)
        .center_y()
        .child(text("Compare with").font(type_::LABEL).color(t.text_secondary))
        .children(chips)
        .child(el().grow(1.0))
        .child(
            button("compare-hold", "Hold as Reference", false)
                .help(format!("Keep {left_name}'s screen as it is now and compare with it"))
                .on_press(|s: &mut State| hold_reference(s)),
        );
    let panel = |key: &str, title: String, px: Option<&Pixels>, about: String| {
        let image = match px {
            Some(px) => el()
                .key(format!("{key}-image"))
                .role("img")
                .label(about)
                .size(PANEL.0, PANEL.1)
                .radius(radius::SM)
                .fill(t.hover)
                .pixels_fit(px, SurfaceFit::Fit),
            None => col()
                .key(format!("{key}-image"))
                .size(PANEL.0, PANEL.1)
                .radius(radius::SM)
                .fill(t.hover)
                .items_center()
                .justify_center()
                .child(text(about).font(type_::LABEL).color(t.text_secondary).wrap().px(12.0)),
        };
        col()
            .key(key.to_owned())
            .gap(6.0)
            .child(text(title).key(format!("{key}-title")).font(type_::LABEL).color(t.text).truncate().w(PANEL.0))
            .child(image)
    };
    let shown = c.shown.as_ref();
    let right_panel = panel(
        "compare-right",
        right_name.clone(),
        shown.map(|v| &v.right),
        if shown.is_some() { format!("{right_name}'s screen") } else { "Drop a PNG here to compare with it".into() },
    );
    let right_panel = right_panel
        .on_drop_files(|s: &mut State, files: &[std::path::PathBuf], tx: &mut Tx| {
            s.split.compare.over_drop = false;
            if let Some(f) = files.iter().find(|f| is_png(f)) {
                drop_reference(s, f);
                tx.request_poll();
            }
        })
        .accepts_files(is_png)
        .on_drop_hover(|s: &mut State, over: bool, _: &mut Tx| s.split.compare.over_drop = over);
    let right_panel = if c.over_drop { right_panel.border(2.0, tok::accent(0, s.dark)) } else { right_panel };
    let panels = row()
        .key("compare-panels")
        .gap(12.0)
        .child(panel("compare-left", left_name.clone(), shown.map(|v| &v.left), format!("{left_name}'s screen")))
        .child(right_panel)
        .child(panel(
            "compare-diff",
            "Diff".into(),
            shown.map(|v| &v.diff),
            match (shown, &c.error) {
                (Some(_), _) => format!("Where {left_name} and {right_name} differ: content in red, rendering noise in amber"),
                (None, Some(e)) => e.clone(),
                (None, None) => "Nothing compared yet".into(),
            },
        ));
    let (score, detail) = match (shown, &c.error) {
        (Some(v), _) => (v.outcome.score(), v.outcome.detail()),
        (None, Some(e)) => ("Not compared".to_owned(), e.clone()),
        (None, None) => ("Not compared".to_owned(), String::new()),
    };
    let status = col()
        .key("compare-score")
        .role("status")
        .label(format!("{score}. {detail}"))
        .gap(2.0)
        .child(text(score).key("compare-score-text").font(type_::TITLE).color(t.text))
        .child(text(detail).key("compare-score-detail").font(type_::LABEL).color(t.text_secondary).wrap());
    let footer = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(status.grow(1.0).min_w(0.0))
        .child(button("compare-refresh", "Refresh", false).help("Compare the screens as they are now").on_press(|s: &mut State| refresh(s)))
        .child(button("compare-close", "Done", true).autofocus().on_press(|s: &mut State| close(s)));
    let card = col()
        .key("compare-sheet")
        .role("dialog")
        .label(format!("Compare {left_name} with {right_name}"))
        // The three panels' width. Left to its content, the card is as tall as the footer's
        // wrapping status line would be at no width, with empty space below the buttons.
        .w(PANEL.0 * 3.0 + 12.0 * 2.0 + 16.0 * 2.0)
        .padding(16.0)
        .gap(12.0)
        .radius(radius::MD)
        .fill(t.card)
        .border(1.0, t.card_border)
        .shadow(8.0, 24.0, Color::BLACK.alpha(0.5))
        .child(text(format!("Compare {left_name}")).key("compare-title").font(type_::TITLE).color(t.text))
        .child(picker)
        .child(panels)
        .child(footer);
    Some(crate::palette::dialog_layer::<State>("compare", card, close))
}

// ----- headless scenes -----------------------------------------------------------------------------

/// `compare-devices`: the iPhone and the Pixel from `split-2`, compared.
pub fn devices_scene(s: &mut State) {
    crate::split_view::split_2_scene(s);
    open(s, 1);
}

/// `compare-reference`: the iPhone against a reference of its own screen with a bar drawn
/// across it, as a change to a layout shows.
pub fn reference_scene(s: &mut State) {
    crate::split_view::split_2_scene(s);
    open(s, 1);
    hold_reference(s);
    if let Some(r) = &mut s.split.compare.reference {
        let w = r.frame.width;
        let (top, bottom) = (r.frame.height / 3, r.frame.height / 3 + r.frame.height / 10);
        for y in top..bottom {
            for x in w / 8..w - w / 8 {
                let i = ((y * w + x) * 4) as usize;
                r.frame.rgba[i..i + 4].copy_from_slice(&[240, 240, 240, 255]);
            }
        }
    }
    refresh(s);
}

/// `compare-alone`: one device on the stage and no reference: the sheet says how to get one.
pub fn alone_scene(s: &mut State) {
    crate::demo(s);
    crate::gradient(s, 402, 874);
    s.split.compare.open = true;
    s.split.compare.left = s.selected.clone();
    refresh(s);
}

/// The compare scenes (`--scene compare-devices`, …).
pub static SCENES: [crate::Scene; 3] =
    [("compare-alone", alone_scene), ("compare-devices", devices_scene), ("compare-reference", reference_scene)];

#[cfg(test)]
mod tests {
    use rune::{Env, Runtime};

    use super::*;

    fn solid(w: u32, h: u32, c: [u8; 4]) -> Frame {
        Frame { width: w, height: h, rgba: c.iter().copied().cycle().take((w * h * 4) as usize).collect() }
    }

    fn bar(f: &mut Frame, y0: u32, y1: u32, c: [u8; 4]) {
        for y in y0..y1 {
            for x in 0..f.width {
                let i = ((y * f.width + x) * 4) as usize;
                f.rgba[i..i + 4].copy_from_slice(&c);
            }
        }
    }

    const WHITE: [u8; 4] = [255, 255, 255, 255];
    const BLACK: [u8; 4] = [0, 0, 0, 255];

    #[test]
    fn identical_screens_score_zero() {
        let a = solid(40, 80, WHITE);
        let (o, ..) = compare(&a, &a.clone()).unwrap();
        assert_eq!((o.mismatch, o.differing, o.content, o.noise, o.stretched), (0.0, 0, 0, 0, false));
        assert_eq!(o.score(), "Identical");
    }

    #[test]
    fn a_changed_bar_scores_its_share_and_is_content() {
        let a = solid(40, 80, WHITE);
        let mut b = a.clone();
        bar(&mut b, 20, 28, BLACK);
        let (o, _, _, overlay) = compare(&a, &b).unwrap();
        assert_eq!(o.differing, 40 * 8);
        assert!((o.mismatch - 0.1).abs() < 1e-9, "a tenth of the screen: {}", o.mismatch);
        assert_eq!(o.score(), "10.00% of pixels differ");
        assert_eq!((o.content, o.noise), (1, 0));
        assert_eq!(o.detail(), "1 region of content, 0 regions of noise · 40x80");
        // Inside the region red, outside the dimmed screen.
        let at = |x: u32, y: u32| overlay.rgba[((y * 40 + x) * 4) as usize..][..3].to_vec();
        let inside = at(20, 24);
        assert!(inside[0] > 150 && inside[1] < 120, "content is red: {inside:?}");
        let outside = at(20, 60);
        assert_eq!(outside, vec![115, 115, 115], "white dimmed to gray");
    }

    #[test]
    fn the_score_never_rounds_a_difference_away() {
        let o = Outcome { width: 1, height: 1, mismatch: 1e-6, differing: 1, compared: 1_000_000, content: 0, noise: 1, stretched: false };
        assert_eq!(o.score(), "<0.01% of pixels differ");
        let o = Outcome { mismatch: 0.999_999, differing: 999_999, ..o };
        assert_eq!(o.score(), ">99.99% of pixels differ");
        let o = Outcome { mismatch: 1.0, differing: 1_000_000, ..o };
        assert_eq!(o.score(), "100.00% of pixels differ");
    }

    #[test]
    fn frames_compare_at_the_left_size_capped() {
        assert_eq!(capped(400, 700, MAX_SIDE), (400, 700));
        assert_eq!(capped(402, 874, MAX_SIDE), (368, 800));
        assert_eq!(capped(1206, 2622, MAX_SIDE), (368, 800));
        assert_eq!(capped(2622, 1206, MAX_SIDE), (800, 368));
        assert_eq!(capped(4000, 1, MAX_SIDE), (800, 1), "never zero");
        let big = solid(1600, 400, WHITE);
        let (o, l, r, d) = compare(&big, &solid(400, 100, WHITE)).unwrap();
        assert_eq!((o.width, o.height), (800, 200));
        assert_eq!([(l.width, l.height), (r.width, r.height), (d.width, d.height)], [(800, 200); 3]);
        assert!(!o.stretched, "the same shape, only smaller");
        let (o, ..) = compare(&solid(40, 80, WHITE), &solid(40, 40, WHITE)).unwrap();
        assert!(o.stretched, "another shape stretches");
        assert!(o.detail().ends_with("sizes differ: the right side stretched to the left's"));
        assert!(compare(&solid(0, 0, WHITE), &big).is_err(), "no frame yet");
    }

    #[test]
    fn resize_picks_the_nearest_pixel() {
        let mut f = solid(2, 2, WHITE);
        bar(&mut f, 1, 2, BLACK);
        let g = resize(&f, 4, 4);
        assert_eq!((g.width, g.height), (4, 4));
        let px = |x: u32, y: u32| g.rgba[((y * 4 + x) * 4) as usize];
        assert_eq!([px(0, 0), px(3, 1), px(0, 2), px(3, 3)], [255, 255, 0, 0]);
    }

    // ----- the sheet, headless -----

    fn runtime(scene: fn(&mut State)) -> Runtime<State> {
        let mut s = crate::init();
        scene(&mut s);
        let mut rt = Runtime::new(s, crate::view::view, (1500.0, 900.0), Env::new(true, 2.0));
        rt.poll = Some(crate::poll);
        rt.frame(0.0);
        settle(&mut rt);
        rt
    }

    fn settle(rt: &mut Runtime<State>) {
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
        }
    }

    fn element(rt: &Runtime<State>, key: &str) -> Option<rune::ElementInfo> {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting)
    }

    fn text_of(rt: &Runtime<State>, key: &str) -> String {
        element(rt, key).and_then(|e| e.text.or(e.label)).unwrap_or_default()
    }

    fn press(rt: &mut Runtime<State>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} on screen"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(rt);
    }

    #[test]
    fn two_devices_show_side_by_side_with_the_diff_and_a_score() {
        let rt = runtime(devices_scene);
        let left = element(&rt, "compare-left-image").expect("the left screen").rect;
        let right = element(&rt, "compare-right-image").expect("the right screen").rect;
        let diff = element(&rt, "compare-diff-image").expect("the diff").rect;
        assert!(left[0] < right[0] && right[0] < diff[0], "left, right, diff in a row: {left:?} {right:?} {diff:?}");
        assert!((left[1] - right[1]).abs() < 1.0 && (right[1] - diff[1]).abs() < 1.0, "side by side");
        assert_eq!(text_of(&rt, "compare-left-title"), crate::split_view::name_of(&rt.state, "A1"));
        assert_eq!(text_of(&rt, "compare-right-title"), crate::split_view::name_of(&rt.state, "pixel_9"));
        let o = &rt.state.split.compare.shown.as_ref().expect("compared").outcome;
        assert!(o.mismatch > 0.5, "a gradient against a green tint: {}", o.mismatch);
        assert!(o.stretched, "an iPhone's shape against a Pixel's");
        assert_eq!(text_of(&rt, "compare-score-text"), o.score());
        assert!(element(&rt, "compare-with-pixel_9").is_some(), "the Pixel is the right side's choice");
    }

    /// The card ends one padding below its last row, however long the status line under it is.
    #[test]
    fn the_card_is_as_tall_as_its_rows() {
        for scene in [alone_scene, devices_scene, reference_scene] {
            let rt = runtime(scene);
            let [_, y, _, h] = element(&rt, "compare-sheet").expect("the card").rect;
            let bottom = ["compare-score", "compare-close"]
                .map(|k| element(&rt, k).unwrap_or_else(|| panic!("{k}")).rect)
                .into_iter()
                .map(|[_, y, _, h]| y + h)
                .fold(0.0, f32::max);
            assert!((y + h - bottom - 16.0).abs() <= 1.0, "the card ends at {}, its rows at {bottom}", y + h);
        }
    }

    #[test]
    fn a_held_reference_is_compared_and_its_change_found() {
        let rt = runtime(reference_scene);
        let c = &rt.state.split.compare;
        assert_eq!(c.right, Some(Side::Reference));
        let o = &c.shown.as_ref().expect("compared").outcome;
        assert!(!o.stretched);
        assert!(o.mismatch > 0.03 && o.mismatch < 0.1, "the bar's share: {}", o.mismatch);
        assert!(o.content >= 1, "the bar is content");
        assert!(text_of(&rt, "compare-right-title").ends_with("(held)"));
        assert!(element(&rt, "compare-with-reference").is_some());
    }

    #[test]
    fn choosing_the_other_side_compares_again() {
        let mut rt = runtime(reference_scene);
        let before = rt.state.split.compare.shown.as_ref().map(|v| v.outcome.clone());
        press(&mut rt, "compare-with-pixel_9");
        assert_eq!(rt.state.split.compare.right, Some(Side::Device("pixel_9".into())));
        let after = rt.state.split.compare.shown.as_ref().map(|v| v.outcome.clone());
        assert_ne!(before, after);
        press(&mut rt, "compare-hold");
        let o = &rt.state.split.compare.shown.as_ref().expect("compared").outcome;
        assert_eq!((rt.state.split.compare.right.clone(), o.differing), (Some(Side::Reference), 0), "the screen held is the screen");
        assert_eq!(text_of(&rt, "compare-score-text"), "Identical");
    }

    #[test]
    fn with_nothing_to_compare_the_sheet_says_how() {
        let rt = runtime(alone_scene);
        assert!(rt.state.split.compare.shown.is_none());
        assert!(text_of(&rt, "compare-score-detail").contains("hold this screen as a reference"));
        assert!(element(&rt, "compare-hold").is_some());
    }

    #[test]
    fn the_pane_menu_opens_it_and_done_closes_it() {
        let mut rt = runtime(crate::split_view::split_2_scene);
        assert!(element(&rt, "compare-sheet").is_none());
        press(&mut rt, "pane-more-2");
        press(&mut rt, "pane-menu-compare");
        assert_eq!(rt.state.split.compare.left.as_deref(), Some("pixel_9"), "the pane's device on the left");
        assert_eq!(rt.state.split.compare.right, Some(Side::Device("A1".into())));
        assert!(element(&rt, "compare-sheet").is_some());
        press(&mut rt, "compare-close");
        assert!(element(&rt, "compare-sheet").is_none());
        assert!(!rt.state.split.compare.open);
    }

    /// The score line and the detail line under it, as the sheet shows them.
    fn score_lines(rt: &Runtime<State>) -> (String, String) {
        (text_of(rt, "compare-score-text"), text_of(rt, "compare-score-detail"))
    }

    #[test]
    fn a_dropped_png_is_the_reference_and_a_failed_one_shows_its_error() {
        let dir = std::env::temp_dir().join(format!("simee-compare-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("golden.png");
        std::fs::write(&path, sim_core::frame::encode_png(&solid(402, 874, WHITE)).unwrap()).unwrap();
        let mut rt = runtime(devices_scene);
        assert_ne!(score_lines(&rt).0, "Not compared", "two devices compared");
        rt.update(|s, _| drop_reference(s, &path));
        settle(&mut rt);
        assert_eq!(rt.state.split.compare.reference.as_ref().map(|r| r.name.as_str()), Some("golden.png"));
        assert_eq!(rt.state.split.compare.right, Some(Side::Reference));
        let score = score_lines(&rt).0;
        assert!(score.ends_with("of pixels differ"), "the reference compared: {score}");
        // A file that doesn't open replaces the diff and score with its error.
        rt.update(|s, _| drop_reference(s, &dir.join("missing.png")));
        settle(&mut rt);
        let (score, detail) = score_lines(&rt);
        assert_eq!(score, "Not compared");
        assert!(detail.contains("missing.png"), "the error is shown: {detail}");
        assert_ne!(element(&rt, "compare-diff-image").map(|e| e.role), Some("img"), "no stale diff image");
        // A grayscale PNG decodes to an error too, shown the same way after a good comparison.
        press(&mut rt, "compare-with-pixel_9");
        assert_ne!(score_lines(&rt).0, "Not compared");
        let gray = dir.join("gray.png");
        let mut png = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png, 4, 4);
            enc.set_color(png::ColorType::Grayscale);
            enc.set_depth(png::BitDepth::Eight);
            enc.write_header().unwrap().write_image_data(&[128; 16]).unwrap();
        }
        std::fs::write(&gray, &png).unwrap();
        rt.update(|s, _| drop_reference(s, &gray));
        settle(&mut rt);
        let (score, detail) = score_lines(&rt);
        assert_eq!(score, "Not compared");
        assert!(detail.contains("gray.png") && detail.contains("Grayscale"), "{detail}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_hold_shows_its_error_instead_of_the_last_score() {
        let mut rt = runtime(devices_scene);
        assert_ne!(score_lines(&rt).0, "Not compared");
        rt.update(|s, _| {
            s.split.compare.left = Some("gone".into());
            hold_reference(s);
        });
        settle(&mut rt);
        let (score, detail) = score_lines(&rt);
        assert_eq!(score, "Not compared");
        assert!(detail.contains("isn't on the stage"), "{detail}");
    }

    /// A PNG header claiming `w` x `h`: enough for the size check, nothing to decode.
    fn header(w: u32, h: u32) -> Vec<u8> {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png.extend_from_slice(&w.to_be_bytes());
        png.extend_from_slice(&h.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        png
    }

    #[test]
    fn an_oversized_png_is_refused_before_decoding() {
        let e = decode_reference(&header(10_000, 10_000)).unwrap_err();
        assert!(e.contains("10000x10000") && e.contains("at most 40000000"), "{e}");
        // Its product overflows a u32 (2^32 wraps to 0).
        let e = decode_reference(&header(65_536, 65_536)).unwrap_err();
        assert!(e.contains("4294967296 pixels"), "{e}");
        assert!(decode_reference(b"not a png").unwrap_err().contains("not a PNG"));
        let ok = sim_core::frame::encode_png(&solid(3, 2, WHITE)).unwrap();
        assert_eq!(decode_reference(&ok).map(|f| (f.width, f.height)), Ok((3, 2)));
    }

    #[test]
    fn stretch_detection_does_not_overflow() {
        let tall = Frame { width: 1, height: 70_000, rgba: vec![255; 70_000 * 4] };
        let wide = Frame { width: 70_000, height: 1, rgba: vec![255; 70_000 * 4] };
        let (o, ..) = compare(&tall, &wide).unwrap();
        assert!(o.stretched);
    }
}
