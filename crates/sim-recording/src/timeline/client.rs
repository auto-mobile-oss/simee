//! The lanes of the program that drove the device (#6296): an agent's messages and tool calls, a test's
//! steps, an app's own log. One lane for each client track, with the label and the color its manifest
//! entry has.
//!
//! A lane is made of rows, top to bottom, each there only when it is needed:
//!
//! - what has no length (messages, log lines, points) as dots;
//! - spans and calls as bars, [`MAX_DEPTH`] rows of them. One inside another by time is under it, and one
//!   that only overlaps another takes a free row. Without an end it runs to the recording's;
//! - how many spans were too deep for those rows;
//! - what couldn't be read of the track.
//!
//! What a row says is untrusted text that may hold a secret the client didn't mark, so the label and every
//! line go through the rules of `recording_events` ([`redact`]) before they are kept.

use std::cmp::Reverse;
use std::collections::HashMap;

use serde_json::{Map, Value};
use sim_core::redact::{self, Home};

use super::Track;
use super::lanes::{self, Cover, Glyph, Hit, Item, Items, SLOP, Target, Tone, View, clock, ns, runs, span_label, worst};
use crate::recording::client::{self, ClientRow, MAX_LABEL};
use crate::recording::manifest::ClientTrack;

/// The rows spans are nested in. Deeper ones are counted.
pub const MAX_DEPTH: usize = 4;
/// One row's height in points, where there are several.
pub const ROW_H: f32 = 10.0;
/// The longest line kept of a row, in characters.
const MAX_TEXT: usize = 120;

/// One client track's lane. Its rows are in [`ClientLane::items`], by time.
#[derive(Clone, Debug, Default)]
pub struct ClientLane {
    /// The track's name.
    pub name: String,
    /// What its header says: the track's label, or its name.
    pub label: String,
    /// Red, green and blue, when the track has a color.
    pub color: Option<[u8; 3]>,
    pub items: Items,
    /// What couldn't be read, in a line for the lane to say.
    pub note: Option<String>,
    /// The program's own `id` of each row, by the row's number.
    ids: Vec<Option<String>>,
    /// Whether each is a span that was never closed.
    unclosed: Vec<bool>,
    /// The row of the lane each is in.
    rows: Vec<u8>,
    /// Which spans and calls wait for their `end`.
    open: HashMap<String, usize>,
    /// An entry that names another track's file is none: its rows would be redacted by the wrong rules.
    pub(super) listed: bool,
    /// How many lines the manifest says there are, how many were read, and how many can't be.
    count: u64,
    read: u64,
    pub(crate) unread: u64,
    problem: Option<String>,
    has_marks: bool,
    depth: u8,
    has_deep: bool,
}

/// `text` as one line of at most `max` characters.
fn line(text: &str, max: usize) -> String {
    let mut out = String::new();
    let mut left = max;
    for word in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
            left = left.saturating_sub(1);
        }
        for c in word.chars() {
            if left == 0 {
                out.push('…');
                return out;
            }
            // A control character may turn the rest of the line round.
            if !c.is_control() {
                out.push(c);
                left -= 1;
            }
        }
    }
    out
}

fn scrub(text: &str) -> String {
    redact::mask_home(&redact::scrub_string(text), Home::host())
}

/// The texts of a row that the lane shows, as `recording_events` gives them.
struct Said(Map<String, Value>);

impl Said {
    fn of(row: &ClientRow) -> Said {
        let given = [
            ("kind", Some(&row.kind)),
            ("id", row.id.as_ref()),
            ("title", row.title.as_ref()),
            ("role", row.role.as_ref()),
            ("level", row.level.as_ref()),
            ("source", row.source.as_ref()),
            ("body", row.body.as_ref()),
            ("error", row.error.as_ref()),
        ];
        let texts = given.into_iter().filter_map(|(name, text)| Some((name.to_owned(), Value::from(text?.as_str()))));
        match redact::redact_client_row(&Value::Object(texts.collect())) {
            Value::Object(map) => Said(map),
            _ => Said(Map::new()),
        }
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.0.get(name).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
    }

    /// What the row is called: its title, or what it says and who said it.
    fn title(&self) -> String {
        let who = [self.get("role"), self.get("level"), self.get("source")].into_iter().flatten().collect::<Vec<_>>().join(" ");
        let text = match (self.get("title"), self.get("body")) {
            (Some(title), _) => title.to_owned(),
            (None, Some(body)) if who.is_empty() => body.to_owned(),
            (None, Some(body)) => format!("{who}: {body}"),
            (None, None) => self.get("kind").unwrap_or("row").to_owned(),
        };
        line(&text, MAX_TEXT)
    }

    /// Why it failed, put after its title.
    fn failure(&self) -> String {
        self.get("error").map_or_else(|| " · failed".to_owned(), |why| format!(" · failed: {}", line(why, MAX_TEXT)))
    }
}

fn failed(row: &ClientRow) -> bool {
    row.ok == Some(false) || row.error.is_some() || matches!(row.level.as_deref(), Some("error" | "fatal"))
}

impl ClientLane {
    pub(super) fn new(track: &ClientTrack) -> ClientLane {
        let label = track.label.as_deref().map(str::trim).filter(|l| !l.is_empty()).unwrap_or(&track.name);
        let color = track.color.as_deref().and_then(|c| client::check_color(c).ok().flatten());
        let part = |c: &str, at: usize| c.get(at..at + 2).and_then(|hex| u8::from_str_radix(hex, 16).ok());
        ClientLane {
            name: track.name.clone(),
            label: line(&scrub(label), MAX_LABEL),
            color: color.and_then(|c| Some([part(&c, 1)?, part(&c, 3)?, part(&c, 5)?])),
            listed: track.file.starts_with("client/"),
            count: track.count,
            ..ClientLane::default()
        }
    }

    /// Takes the track's next line. An open span is joined to its `end` as [`client::join`] does it; false
    /// when an `end` closes nothing.
    pub(super) fn push(&mut self, row: &ClientRow) -> bool {
        self.read += 1;
        let t = ns(row.at.unwrap_or(row.t));
        let tone = if failed(row) { Tone::Failed } else { Tone::Plain };
        if row.kind == "end" {
            let started = row.id.as_ref().and_then(|id| self.open.remove(id));
            let Some((i, item)) = started.and_then(|i| Some((i, self.items.items.get_mut(i)?))) else { return false };
            item.end = t.max(item.t);
            self.unclosed[i] = false;
            if tone == Tone::Failed && item.tone != Tone::Failed {
                item.tone = tone;
                item.text.push_str(&Said::of(row).failure());
            }
            return true;
        }
        if let (true, Some(id)) = (row.open, &row.id) {
            self.open.insert(id.clone(), self.items.len());
        }
        let said = Said::of(row);
        let mut text = said.title();
        if tone == Tone::Failed && (row.error.is_some() || row.ok == Some(false)) {
            text.push_str(&said.failure());
        }
        self.ids.push(said.get("id").map(str::to_owned));
        self.unclosed.push(row.open);
        self.items.push(Item { t, end: t.saturating_add(row.d_ns.map_or(0, ns)), tone, text });
        true
    }

    /// The track can't be read, or not to its end: the lane says why.
    pub fn cant_read(&mut self, why: &str) {
        self.problem = Some(line(&scrub(why.lines().next().unwrap_or("")), MAX_TEXT));
    }

    /// The latest time in it, as far as rows say.
    pub(super) fn last_ns(&self) -> u64 {
        self.items.items.iter().zip(&self.unclosed).map(|(i, open)| if *open { i.t } else { i.end }).max().unwrap_or(0)
    }

    /// Puts the rows in the order of their time and finds each its place, in a recording that ends at `end_ns`.
    pub(super) fn finish(&mut self, end_ns: u64) {
        self.open.clear();
        let mut all: Vec<_> = std::mem::take(&mut self.items.items)
            .into_iter()
            .zip(std::mem::take(&mut self.ids))
            .zip(std::mem::take(&mut self.unclosed))
            .collect();
        // Stable, as the lanes' own sort: rows of one time stay in the file's order.
        all.sort_by_key(|((item, _), _)| item.t);
        let mut items = Vec::with_capacity(all.len());
        for ((mut item, id), unclosed) in all {
            let last = end_ns.max(item.t);
            item.end = if unclosed { last } else { item.end.min(last) };
            items.push(item);
            self.ids.push(id);
            self.unclosed.push(unclosed);
        }
        self.items.set(items);
        self.place();
        let missing = self.unread.max(self.count.saturating_sub(self.read));
        self.note = match &self.problem {
            Some(why) => Some(format!("Can't read this track: {why}")),
            None if missing > 0 => Some(format!("Can't read {missing} of this track's {} rows", self.read + missing)),
            None => None,
        };
    }

    /// The row each is in. A span goes under those it lies in, to the first row that is free there; it costs
    /// the same however many are open.
    fn place(&mut self) {
        let items = &self.items.items;
        self.has_marks = items.iter().any(|i| i.end == i.t);
        let first = usize::from(self.has_marks);
        let mut order: Vec<usize> = (0..items.len()).filter(|&i| items[i].end > items[i].t).collect();
        // Of two that start together the longer is the outer one.
        order.sort_by_key(|&i| (items[i].t, Reverse(items[i].end)));
        let mut ends = [0u64; MAX_DEPTH];
        let mut found: Vec<Option<usize>> = vec![Some(0); items.len()];
        self.depth = 0;
        self.has_deep = false;
        for i in order {
            let Item { t, end, .. } = items[i];
            let under = ends.iter().rposition(|&e| e > t && e >= end).map_or(0, |row| row + 1);
            let row = (under..MAX_DEPTH).find(|&row| ends[row] <= t);
            match row {
                Some(row) => {
                    ends[row] = end;
                    self.depth = self.depth.max(row as u8 + 1);
                }
                None => self.has_deep = true,
            }
            found[i] = row.map(|row| first + row);
        }
        let deep = first + usize::from(self.depth);
        self.rows = found.into_iter().map(|row| row.unwrap_or(deep) as u8).collect();
    }

    /// The program's own `id` of row `row`, when it gave one.
    pub fn id(&self, row: usize) -> Option<&str> {
        self.ids.get(row)?.as_deref()
    }

    /// How many rows the lane is made of, at least one.
    pub fn row_count(&self) -> u8 {
        (u8::from(self.has_marks) + self.depth + u8::from(self.has_deep) + u8::from(self.note.is_some())).max(1)
    }

    /// The row that says how many spans were too deep, and the one of [`ClientLane::note`].
    pub(super) fn deep_row(&self) -> Option<u8> {
        self.has_deep.then(|| u8::from(self.has_marks) + self.depth)
    }

    pub(super) fn note_row(&self) -> Option<u8> {
        self.note.is_some().then(|| self.row_count() - 1)
    }

    /// The lane's height in points.
    pub fn height(&self) -> f32 {
        (ROW_H * f32::from(self.row_count())).max(lanes::height(Track::Client(0)))
    }
}

/// The rows that may overlap `[t0, t1)`. A program's last rows may come a little after the recording's end:
/// they are at the end.
fn around(view: &View, lane: &ClientLane, t0: u64, t1: u64) -> std::ops::Range<usize> {
    lane.items.around(t0, if t1 >= view.duration_ns() { u64::MAX } else { t1 })
}

/// A client's lane: a dot for each column with rows of no length, and per row the columns that spans cover,
/// run together. In the row of spans that were too deep a glyph's count is how many it stands for, each
/// counted once. At most a glyph for each column of a row.
pub fn glyphs(view: &View, lane: &ClientLane) -> Vec<Glyph> {
    let cols = view.columns();
    let mut dots = vec![None; cols];
    let mut covers: Vec<Cover> = (0..lane.row_count()).map(|_| Cover::new(cols)).collect();
    let mut begin = vec![0u32; if lane.has_deep { cols } else { 0 }];
    let range = around(view, lane, view.t0(), view.t1());
    for (item, &row) in lane.items.items[range.clone()].iter().zip(&lane.rows[range]) {
        if item.end == item.t {
            if item.t >= view.t0() {
                worst(&mut dots[view.clamp_column(item.t)], item.tone);
            }
        } else if item.end > view.t0() {
            let (c0, c1) = (view.clamp_column(item.t), view.clamp_column(item.end - 1));
            covers[usize::from(row)].add(c0, c1, item.tone);
            if Some(row) == lane.deep_row() {
                begin[c0] += 1;
            }
        }
    }
    let mut out = Vec::new();
    for (row, cover) in covers.iter().enumerate() {
        let row = row as u8;
        if Some(row) != lane.deep_row() {
            runs(&cover.cells(), row, true, true, &mut out);
            continue;
        }
        // One for each stretch without a gap, whatever its tones: no span reaches over two.
        let mut stretch: Option<Glyph> = None;
        for (c, cell) in cover.cells().into_iter().enumerate() {
            let Some((tone, _)) = cell else {
                out.extend(stretch.take());
                continue;
            };
            let g = stretch.get_or_insert(Glyph { c0: c, c1: c, row, tone, count: 0, bar: true });
            (g.c1, g.tone, g.count) = (c, g.tone.max(tone), g.count + begin[c]);
        }
        out.extend(stretch);
    }
    runs(&dots, 0, false, false, &mut out);
    out
}

/// What is under `x`, and `fy` down the lane (0 to 1): the nearest row there within [`SLOP`] points, the
/// innermost of several, or what the lane can't show. `None` where there is only the time.
pub(super) fn hit(view: &View, lane: &ClientLane, track: Track, x: f32, fy: f32) -> Option<Hit> {
    let t = view.t_at(x);
    let step = (view.span() / view.columns() as u64).max(1);
    let row = ((fy.clamp(0.0, 0.999) * f32::from(lane.row_count())) as u8).min(lane.row_count() - 1);
    if Some(row) == lane.note_row() {
        return Some(Hit { track, t, text: lane.note.clone()?, target: Target::Time });
    }
    let (lo, hi) = (view.t_at(x - SLOP), view.t_at(x + SLOP).saturating_add(1));
    let range = around(view, lane, lo, hi);
    let mut others = 0usize;
    let mut near: Option<((u64, u64), usize, &Item)> = None;
    for (i, item) in range.clone().zip(&lane.items.items[range]) {
        if item.end < lo || lane.rows.get(i) != Some(&row) {
            continue;
        }
        others += 1;
        let begin = item.t.min(view.duration_ns());
        let far = (if t < begin { begin - t } else { t.saturating_sub(item.end) }, item.end - item.t);
        if near.is_none_or(|(least, ..)| far < least) {
            near = Some((far, i, item));
        }
    }
    let (_, i, item) = near?;
    let mut text = format!("{} · {}", item.text, clock(item.t, step));
    if item.end > item.t {
        text.push_str(&format!(" for {}", span_label(item.end - item.t)));
    }
    if lane.unclosed.get(i) == Some(&true) {
        text.push_str(" (still open)");
    }
    if others > 1 {
        text.push_str(&format!(" (+{} near)", others - 1));
    }
    let t = if (item.t..=item.end).contains(&t) { t } else { item.t };
    Some(Hit { track, t, text, target: Target::Row(track, i) })
}

#[cfg(test)]
mod tests;
