//! The timeline as a display list (#6293): the shapes of the ruler and the lanes for the span on
//! screen, for a painter that knows nothing of recordings. The desktop's canvas and the web
//! player's paint the same list, so what a lane looks like is decided here, once.
//!
//! - [`List::draw`] is what lies still: the ruler, its labels and each lane's marks. It needs the
//!   [`View`], the [`Data`], where the lanes are and a [`Theme`], and is drawn again only when one
//!   of those changes. Its size follows the width, not the rows: at most one shape for each column and tone in a
//!   lane's row (a perf metric also has its line, and there may be [`lanes::MAX_BARS`]
//!   attachments for each column).
//! - [`List::draw_over`] is what moves over it: the selected range, the line under the pointer and
//!   the playhead, a handful of shapes. They are a list of their own, so that a playing cursor
//!   never draws the lanes again.
//! - A [`Shape`] says where it is and its [`Role`], which the painter has a color for. Text has a
//!   place and a role, no font.
//!
//! Everything is in points from the top left of the ruler. Shapes are painted in the list's order.

use std::ops::Range;

use super::Track;
use super::client;
use super::lanes::{self, Data, FLOW_ROWS, Glyph, Lane, PERF_METRICS, RULER_H, Tone, View};

/// Sizes a painter picks, in points. The default is the desktop's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Theme {
    /// The ruler's height; the lanes begin under it.
    pub ruler: f32,
    /// How far a tick reaches up into the ruler.
    pub tick: f32,
    /// The least room right of a tick for its label.
    pub label_room: f32,
    /// The gap between two lanes, whose middle the line between them takes.
    pub gap: f32,
    /// A dot's radius, for one row and for several in its column.
    pub dot: f32,
    pub dot_many: f32,
    /// A bar's height as a share of its row (0 to 1).
    pub bar: f32,
    /// How far the video's band and the attachments stay off their lane's edges.
    pub inset: f32,
    /// Whether an attachment has its name in it where there is room.
    pub names: bool,
}

impl Default for Theme {
    fn default() -> Theme {
        Theme { ruler: RULER_H, tick: 5.0, label_room: 24.0, gap: 2.0, dot: 2.5, dot_many: 3.5, bar: 0.5, inset: 3.0, names: false }
    }
}

/// The narrowest attachment with its name in it, and the name's distance from both ends.
const NAME_MIN: f32 = 44.0;
const NAME_PAD: f32 = 6.0;
/// The room a character of a number takes.
const COUNT_CHAR: f32 = 7.0;

/// What a shape stands for: the painter's key to its color and opacity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    /// The ruler's lower edge.
    Ruler,
    /// A tick, down through the lanes.
    Tick,
    /// A tick's time, and what a client's lane says in words: how many spans are too deep for it, or what
    /// can't be read.
    Label,
    /// The line between two lanes.
    Divider,
    /// The video lane's band, which pictures may fill.
    Video,
    /// A dot in a lane, colored by the tone, or by the lane where that is [`Tone::Plain`]: a client's may
    /// have a color of its own ([`client::ClientLane::color`]).
    Dot(Track, Tone),
    /// A bar in a lane, colored the same way.
    Bar(Track, Tone),
    /// A column's log lines.
    Lines,
    /// A column with an error among its log lines.
    Error,
    /// A column's least to greatest sample of [`PERF_METRICS`]' metric.
    Spread(usize),
    /// That metric's line.
    Metric(usize),
    /// An attachment, where it begins, and its name.
    Attachment,
    AttachmentStart,
    AttachmentName,
    /// The selected range.
    Range,
    /// The line under the pointer.
    Pointer,
    /// The playhead: its line and its knob, on the ruler's lower edge.
    Playhead,
}

/// One thing to paint.
#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    /// A filled rectangle: x, y, width, height.
    Rect { at: [f32; 4], role: Role },
    /// A line that is upright or level, with square ends at `from` and `to`.
    Line { from: [f32; 2], to: [f32; 2], width: f32, role: Role },
    /// A dot around `from`, or a line with round ends when `to` is another place.
    Mark { from: [f32; 2], to: [f32; 2], width: f32, role: Role },
    /// A line through [`List::points`]' `points`, two or more.
    Path { points: Range<usize>, width: f32, role: Role },
    /// One line of text in a box (x, y, width, height), from its left; the painter cuts what doesn't fit.
    Text { at: [f32; 4], text: String, role: Role },
}

impl Shape {
    pub fn role(&self) -> Role {
        match self {
            Shape::Rect { role, .. }
            | Shape::Line { role, .. }
            | Shape::Mark { role, .. }
            | Shape::Path { role, .. }
            | Shape::Text { role, .. } => *role,
        }
    }
}

/// What lies over the lanes and moves with the cursor and the pointer.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Over {
    /// The playhead's time.
    pub t_ns: u64,
    /// The selected range.
    pub range: Option<(u64, u64)>,
    /// Where the pointer is, in points from the left, while it is over the timeline.
    pub pointer: Option<f32>,
}

/// Shapes in painting order. Drawing into one again reuses its memory.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct List {
    pub shapes: Vec<Shape>,
    /// The points of every [`Shape::Path`].
    pub points: Vec<[f32; 2]>,
    /// Width and height.
    pub size: [f32; 2],
}

/// The radius of the playhead's knob: it ends under the ruler's labels.
const KNOB: f32 = 3.5;

/// The height of the ruler and `lanes` under it.
pub fn height(lanes: &[Lane], theme: &Theme) -> f32 {
    theme.ruler + lanes.last().map_or(0.0, |l| l.y + l.h)
}

impl List {
    fn begin(&mut self, view: &View, lanes: &[Lane], theme: &Theme) -> [f32; 2] {
        self.shapes.clear();
        self.points.clear();
        self.size = [view.columns() as f32, height(lanes, theme)];
        self.size
    }

    fn rect(&mut self, at: [f32; 4], role: Role) {
        self.shapes.push(Shape::Rect { at, role });
    }

    fn line(&mut self, from: [f32; 2], to: [f32; 2], width: f32, role: Role) {
        self.shapes.push(Shape::Line { from, to, width, role });
    }

    fn dot(&mut self, at: [f32; 2], r: f32, role: Role) {
        self.shapes.push(Shape::Mark { from: at, to: at, width: r * 2.0, role });
    }

    /// Draws the ruler and `lanes` (as [`lanes::layout_of`] places them) for the span on screen.
    pub fn draw(&mut self, view: &View, data: &Data, lanes: &[Lane], theme: &Theme) {
        let [w, h] = self.begin(view, lanes, theme);
        let (ticks, _) = lanes::ruler(view);
        for (x, _) in &ticks {
            self.line([*x, theme.ruler - theme.tick], [*x, h], 1.0, Role::Tick);
        }
        self.line([0.0, theme.ruler - 0.5], [w, theme.ruler - 0.5], 1.0, Role::Ruler);
        for lane in lanes {
            let top = theme.ruler + lane.y;
            if lane.y > 0.0 {
                self.line([0.0, top - theme.gap / 2.0], [w, top - theme.gap / 2.0], 1.0, Role::Divider);
            }
            self.lane(view, data, *lane, top, theme);
        }
        for (x, text) in ticks {
            if x + 2.0 < w - theme.label_room {
                self.shapes.push(Shape::Text { at: [x + 3.0, 0.0, w - x - 3.0, theme.ruler], text, role: Role::Label });
            }
        }
    }

    /// Draws `over` for the lanes [`List::draw`] draws, into a list of its own.
    pub fn draw_over(&mut self, view: &View, over: &Over, lanes: &[Lane], theme: &Theme) {
        let [w, h] = self.begin(view, lanes, theme);
        if let Some((a, b)) = over.range {
            let (x0, x1) = (view.x_of(a).max(0.0).min(w), view.x_of(b).max(0.0).min(w));
            if x1 > x0 {
                self.rect([x0, 0.0, (x1 - x0).max(1.0), h], Role::Range);
            }
        }
        if let Some(x) = over.pointer {
            self.line([x, 0.0], [x, h], 1.0, Role::Pointer);
        }
        let x = view.x_of(over.t_ns);
        if (0.0..=w).contains(&x) {
            // Under the ruler's labels, so that the time it is at can be read.
            self.line([x, theme.ruler], [x, h], 1.5, Role::Playhead);
            self.dot([x, theme.ruler], KNOB, Role::Playhead);
        }
    }

    fn lane(&mut self, view: &View, data: &Data, lane: Lane, top: f32, theme: &Theme) {
        let row_h = lane.h / FLOW_ROWS as f32;
        match lane.track {
            Track::Video => self.rect([0.0, top + theme.inset, view.columns() as f32, lane.h - 2.0 * theme.inset], Role::Video),
            Track::Input | Track::Device | Track::App | Track::Markers => {
                let glyphs = data.items(lane.track).map(|i| lanes::marks(view, i)).unwrap_or_default();
                self.glyphs(&glyphs, top, lane.h, lane.track, theme);
            }
            Track::Network => self.glyphs(&lanes::flows(view, data), top, row_h, lane.track, theme),
            Track::Signposts => self.glyphs(&lanes::signposts(view, data), top, row_h, lane.track, theme),
            Track::Logs => self.logs(view, data, top, lane.h),
            Track::Perf => self.perf(view, data, top, lane.h),
            Track::Attachments => self.attachments(view, data, top, lane.h, theme),
            Track::Client(_) => self.client(view, data, lane, top, theme),
        }
    }

    fn client(&mut self, view: &View, data: &Data, lane: Lane, top: f32, theme: &Theme) {
        let Some(track) = data.client(lane.track) else { return };
        let (row_h, w) = (lane.h / f32::from(track.row_count()), view.columns() as f32);
        let (deep, mut drawn): (Vec<Glyph>, Vec<Glyph>) =
            client::glyphs(view, track).into_iter().partition(|g| Some(g.row) == track.deep_row());
        for (i, g) in deep.iter().enumerate() {
            let text = format!("+{}", g.count);
            let (x, y) = (g.c0 as f32, top + f32::from(g.row) * row_h);
            // Up to the next number.
            let room = deep.get(i + 1).map_or(w, |next| next.c0 as f32) - x;
            if room < COUNT_CHAR * (text.len() + 1) as f32 {
                drawn.push(*g);
                continue;
            }
            self.rect([x, y + row_h - 1.0, (g.c1 - g.c0 + 1) as f32, 1.0], Role::Bar(lane.track, g.tone));
            self.shapes.push(Shape::Text { at: [x, y, room, row_h], text, role: Role::Label });
        }
        self.glyphs(&drawn, top, row_h, lane.track, theme);
        if let (Some(row), Some(note)) = (track.note_row(), &track.note) {
            let y = top + f32::from(row) * row_h;
            self.shapes.push(Shape::Text { at: [2.0, y, (w - 2.0).max(0.0), row_h], text: note.clone(), role: Role::Label });
        }
    }

    fn glyphs(&mut self, glyphs: &[Glyph], top: f32, row_h: f32, track: Track, theme: &Theme) {
        for g in glyphs {
            let y = top + f32::from(g.row) * row_h;
            if g.bar {
                let w = (g.c1 - g.c0 + 1) as f32;
                let above = row_h * ((1.0 - theme.bar) / 2.0);
                self.rect([g.c0 as f32, y + above, w, (row_h * theme.bar).max(2.0)], Role::Bar(track, g.tone));
            } else {
                let r = if g.count > 1 { theme.dot_many } else { theme.dot };
                self.dot([g.c0 as f32 + 0.5, y + row_h / 2.0], r, Role::Dot(track, g.tone));
            }
        }
    }

    fn logs(&mut self, view: &View, data: &Data, top: f32, h: f32) {
        let density = lanes::logs(view, data);
        for (c, errors) in density.errors.iter().enumerate() {
            let level = density.level(c);
            if level > 0.0 {
                let bar = (h - 2.0) * level;
                self.rect([c as f32, top + h - 1.0 - bar, 1.0, bar], Role::Lines);
            }
            if *errors > 0 {
                let x = c as f32 + 0.5;
                self.line([x, top], [x, top + h], 1.0, Role::Error);
            }
        }
    }

    fn perf(&mut self, view: &View, data: &Data, top: f32, h: f32) {
        let row_h = h / PERF_METRICS.len() as f32;
        for (i, metric) in PERF_METRICS.iter().enumerate() {
            let spark = lanes::spark(view, data, metric);
            let (y0, room) = (top + i as f32 * row_h + 1.5, row_h - 3.0);
            let y = |f: f32| y0 + room * (1.0 - f);
            let first = self.points.len();
            for (c, col) in spark.cols.iter().enumerate() {
                let Some([lo, hi, last]) = *col else { continue };
                let x = c as f32 + 0.5;
                if hi > lo {
                    self.line([x, y(lo)], [x, y(hi)], 1.0, Role::Spread(i));
                }
                self.points.push([x, y(last)]);
            }
            match self.points[first..] {
                [] => {}
                [only] => {
                    self.points.truncate(first);
                    self.dot(only, 1.5, Role::Metric(i));
                }
                _ => self.shapes.push(Shape::Path { points: first..self.points.len(), width: 1.5, role: Role::Metric(i) }),
            }
        }
    }

    fn attachments(&mut self, view: &View, data: &Data, top: f32, h: f32, theme: &Theme) {
        let (y, tall) = (top + theme.inset, h - 2.0 * theme.inset);
        for b in lanes::attachments(view, data) {
            let (x, w) = (b.c0 as f32, (b.c1 - b.c0 + 1) as f32);
            self.rect([x, y, w, tall], Role::Attachment);
            self.line([x + 0.5, y], [x + 0.5, top + h - theme.inset], 1.0, Role::AttachmentStart);
            if let Some(a) = data.attachments.get(b.index).filter(|_| theme.names && w > NAME_MIN) {
                let at = [x + NAME_PAD, y, w - 2.0 * NAME_PAD, tall];
                self.shapes.push(Shape::Text { at, text: a.name.clone(), role: Role::AttachmentName });
            }
        }
    }
}

#[cfg(test)]
mod tests;
