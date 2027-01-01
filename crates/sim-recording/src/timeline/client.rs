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

use std::collections::HashMap;

use serde_json::Value;
use sim_core::redact;

use super::Track;
use super::lanes::{self, Cover, Glyph, Hit, Item, Items, SLOP, Target, Tone, View, clock, ns, runs, span_label, worst};
use crate::order::sort_by_key;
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
    /// The track's name by [`client::names`]: a key, which may hold anything, so [`ClientLane::label`] is what to show.
    pub name: String,
    /// What its header says: the track's label, or its name.
    pub label: String,
    /// Red, green and blue, when the track has a color.
    pub color: Option<[u8; 3]>,
    pub items: Items,
    /// What couldn't be read, in a line for the lane to say.
    pub note: Option<String>,
    /// By the row's number.
    own: Vec<Own>,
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
    /// Not all of the track has come: the lines that are missing may yet.
    pub(crate) partial: bool,
    problem: Option<String>,
    has_marks: bool,
    depth: u8,
    has_deep: bool,
}

/// `text` cut to `max` characters.
fn cut(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", text[..end].trim_end()),
        None => text.to_owned(),
    }
}

/// The text of a row's field `name` as the lane shows it; `None` for one that says nothing.
fn said(name: &str, text: Option<&str>) -> Option<String> {
    Some(redact::redact_client_text(name, text?)).filter(|t| !t.is_empty())
}

/// The role, level and source of a row.
fn who(row: &ClientRow) -> String {
    let mut who = String::new();
    for (name, text) in [("role", &row.role), ("level", &row.level), ("source", &row.source)] {
        if let Some(text) = said(name, text.as_deref()) {
            who.push_str(if who.is_empty() { "" } else { " " });
            who.push_str(&text);
        }
    }
    who
}

/// The row as JSON, redacted as the lane's texts are.
pub(crate) fn shown(row: &ClientRow) -> Option<String> {
    let mut value: Value = serde_json::from_slice(serde_json::to_string(row).ok()?.as_bytes()).ok()?;
    if row.body.is_some() && redact::is_secret_key(&who(row)) {
        value["body"] = redact::REDACTED.into();
    }
    serde_json::to_string(&redact::redact_shown_client_row(&value)).ok()
}

/// What a row is called: its title, or what it says and who said it.
fn title(row: &ClientRow) -> String {
    let text = said("title", row.title.as_deref()).or_else(|| {
        let body = said("body", row.body.as_deref())?;
        let who = who(row);
        if who.is_empty() {
            return Some(body);
        }
        let text = format!("{who}: {body}");
        // Together they may be a secret's name and its value, where neither alone is.
        if redact::is_secret_key(&who) { said("title", Some(&text)) } else { Some(text) }
    });
    cut(&text.or_else(|| said("kind", Some(&row.kind))).unwrap_or_else(|| "row".to_owned()), MAX_TEXT)
}

/// Why it failed, put after its title.
fn failure(row: &ClientRow) -> String {
    said("error", row.error.as_deref()).map_or_else(|| " · failed".to_owned(), |why| format!(" · failed: {}", cut(&why, MAX_TEXT)))
}

/// What a line of the track says, redacted. That takes a while for long ones, so who reads a track again gives a lane what the
/// lines that are the same still say ([`ClientLane::into_said`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Said {
    /// The row's title and why it failed; of an `end`, why alone.
    pub(crate) text: String,
    pub(crate) id: Option<String>,
}

impl Said {
    fn of(row: &ClientRow) -> Said {
        #[cfg(test)]
        tests::SAID.with(|n| n.set(n.get() + 1));
        if row.kind == "end" {
            return Said { text: failure(row), id: None };
        }
        let mut text = title(row);
        if row.error.is_some() || row.ok == Some(false) {
            text.push_str(&failure(row));
        }
        Said { text, id: said("id", row.id.as_deref()) }
    }
}

/// What a lane has of a row beside its item.
#[derive(Clone, Debug, Default)]
struct Own {
    /// The program's own `id`.
    id: Option<String>,
    /// A span that was never closed.
    unclosed: bool,
    /// How much of the item's text the row itself says: why its `end` says it failed comes after that.
    len: usize,
}

fn failed(row: &ClientRow) -> bool {
    row.ok == Some(false) || row.error.is_some() || matches!(row.level.as_deref(), Some("error" | "fatal"))
}

/// What a track is called: its label, or its name, as its lane's header says it.
pub fn label(track: &ClientTrack) -> String {
    let label = said("label", track.label.as_deref()).or_else(|| said("label", Some(&track.name)));
    cut(&label.unwrap_or_else(|| Track::Client(0).name().to_owned()), MAX_LABEL)
}

/// The track's color as `#rrggbb`, when it has one: a manifest from elsewhere may say anything there.
pub fn color(track: &ClientTrack) -> Option<String> {
    track.color.as_deref().and_then(|c| client::check_color(c).ok().flatten())
}

impl ClientLane {
    pub(super) fn new(track: &ClientTrack, name: String) -> ClientLane {
        let part = |c: &str, at: usize| c.get(at..at + 2).and_then(|hex| u8::from_str_radix(hex, 16).ok());
        ClientLane {
            name,
            label: label(track),
            color: color(track).and_then(|c| Some([part(&c, 1)?, part(&c, 3)?, part(&c, 5)?])),
            listed: track.file.starts_with("client/"),
            count: track.count,
            ..ClientLane::default()
        }
    }

    /// Takes the track's next line. An open span is joined to its `end` as [`client::join`] does it; false
    /// when an `end` closes nothing. `said` is what the line says, when that is known.
    pub(super) fn push(&mut self, row: &ClientRow, said: Option<Said>) -> bool {
        self.read += 1;
        let t = ns(row.at.unwrap_or(row.t));
        let tone = if failed(row) { Tone::Failed } else { Tone::Plain };
        if row.kind == "end" {
            let started = row.id.as_ref().and_then(|id| self.open.remove(id));
            let Some((i, item)) = started.and_then(|i| Some((i, self.items.items.get_mut(i)?))) else { return false };
            item.end = t.max(item.t);
            self.own[i].unclosed = false;
            if tone == Tone::Failed && item.tone != Tone::Failed {
                item.tone = tone;
                item.text.push_str(&said.unwrap_or_else(|| Said::of(row)).text);
            }
            return true;
        }
        if let (true, Some(id)) = (row.open, &row.id) {
            self.open.insert(id.clone(), self.items.len());
        }
        let Said { text, id } = said.unwrap_or_else(|| Said::of(row));
        self.own.push(Own { id, unclosed: row.open, len: text.len() });
        self.items.push(Item { t, end: t.saturating_add(row.d_ns.map_or(0, ns)), tone, text });
        true
    }

    /// The track can't be read, or not to its end: the lane says why.
    pub fn cant_read(&mut self, why: &str) {
        self.problem = Some(cut(&said("error", why.lines().next()).unwrap_or_default(), MAX_TEXT));
    }

    /// What each row says, and what its `end` added: to give it to [`ClientLane::push`] when the track is read again.
    pub(crate) fn into_said(self) -> impl Iterator<Item = (Said, Option<String>)> {
        self.items.items.into_iter().zip(self.own).map(|(mut item, own)| {
            let end = item.text.split_off(own.len);
            (Said { text: item.text, id: own.id }, Some(end).filter(|end| !end.is_empty()))
        })
    }

    /// The latest time in it, as far as rows say.
    pub(super) fn last_ns(&self) -> u64 {
        self.items.items.iter().zip(&self.own).map(|(i, own)| if own.unclosed { i.t } else { i.end }).max().unwrap_or(0)
    }

    /// Puts the rows in the order of their time and finds each its place, in a recording that ends at `end_ns`.
    pub(super) fn finish(&mut self, end_ns: u64) {
        self.open.clear();
        let mut all: Vec<_> = std::mem::take(&mut self.items.items).into_iter().zip(std::mem::take(&mut self.own)).collect();
        // Stable, as the lanes' own sort: rows of one time stay in the file's order.
        sort_by_key(&mut all, |(item, _)| (item.t, 0));
        let mut items = Vec::with_capacity(all.len());
        for (mut item, own) in all {
            let last = end_ns.max(item.t);
            item.end = if own.unclosed { last } else { item.end.min(last) };
            items.push(item);
            self.own.push(own);
        }
        self.items.set(items);
        self.place();
        let missing = self.unread.max(if self.partial { 0 } else { self.count.saturating_sub(self.read) });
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
        sort_by_key(&mut order, |&i| (items[i].t, !items[i].end));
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
        self.own.get(row)?.id.as_deref()
    }

    /// Which of the lane's rows row `row` is drawn in, from the top.
    pub fn row(&self, row: usize) -> u8 {
        self.rows.get(row).copied().unwrap_or(0)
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
    if lane.own.get(i).is_some_and(|own| own.unclosed) {
        text.push_str(" (still open)");
    }
    if others > 1 {
        text.push_str(&format!(" (+{} near)", others - 1));
    }
    let t = if (item.t..=item.end).contains(&t) { t } else { item.t };
    Some(Hit { track, t, text, target: Target::Row(track, i) })
}

#[cfg(test)]
pub(crate) mod tests;
