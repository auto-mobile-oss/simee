//! The timeline of a [`Recording`]: the span on screen, where the lanes are, what to paint and what is under
//! the pointer. All of it is `simee-recording`'s ([`lanes`], [`List`]), as in the desktop.

use std::borrow::Cow;

use serde::{Deserialize, Serialize};
use sim_recording::rows;
use sim_recording::timeline::Track;
use sim_recording::timeline::lanes::{self, Lane, Press, Target, View};
use sim_recording::timeline::list::{self, List, Over, Theme};
use sim_recording::untrusted::Error;

use crate::fault::Fault;
use crate::recording::Recording;
use crate::{json, pack};

type Result<T> = std::result::Result<T, Fault>;

/// The largest size a page may give a part of the timeline, in points.
const MAX_POINTS: f32 = 256.0;

/// The sizes a page may set, in points; one that it leaves out is the desktop's. In JSON all numbers here are `f64`: reading
/// and writing an `f32` is 5 KB of code of its own.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Sizes {
    ruler: Option<f64>,
    tick: Option<f64>,
    label_room: Option<f64>,
    gap: Option<f64>,
    dot: Option<f64>,
    dot_many: Option<f64>,
    bar: Option<f64>,
    inset: Option<f64>,
    names: Option<bool>,
}

#[derive(Serialize)]
struct Placed<'a> {
    name: Cow<'static, str>,
    label: &'a str,
    y: f64,
    height: f64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Under<'a> {
    lane: Cow<'static, str>,
    t_ns: u64,
    text: &'a str,
    /// The row there, if one is near enough.
    row: Option<usize>,
}

/// See the module's comment.
#[derive(Debug)]
pub struct Timeline {
    view: View,
    hidden: Vec<Track>,
    /// The clients' lanes among them, by name: which tracks there are, and so their numbers, is the recording's.
    hidden_clients: Vec<String>,
    theme: Theme,
    /// What was drawn last, whose memory the next one reuses, and its texts.
    list: List,
    over: List,
    texts: String,
}

impl Timeline {
    /// All of `recording` across `width` points.
    pub fn new(recording: &Recording, width: f32) -> Timeline {
        Timeline {
            view: View::new(recording.cursor().duration_ns(), width),
            hidden: Vec::new(),
            hidden_clients: Vec::new(),
            theme: Theme::default(),
            list: List::default(),
            over: List::default(),
            texts: String::new(),
        }
    }

    /// Sizes as JSON: `{ruler, tick, labelRoom, gap, dot, dotMany, bar, inset, names}`, each optional.
    pub fn set_theme(&mut self, sizes: &str) -> Result<()> {
        let bad = |why: String| Fault::plain(&Error::Format(format!("the timeline's sizes: {why}")));
        let s: Sizes = serde_json::from_slice(sizes.as_bytes()).map_err(|e| bad(e.to_string()))?;
        let given = [s.ruler, s.tick, s.label_room, s.gap, s.dot, s.dot_many, s.bar, s.inset];
        if !given.into_iter().flatten().all(|n| (0.0..=f64::from(MAX_POINTS)).contains(&n)) || s.bar.is_some_and(|n| n > 1.0) {
            // As a whole number: writing an `f32` is code of its own.
            let most = MAX_POINTS as u32;
            return Err(bad(format!("each is from 0 to {most}, and a bar's share at most 1")));
        }
        let d = Theme::default();
        let size = |given: Option<f64>, own: f32| given.map_or(own, |n| n as f32);
        self.theme = Theme {
            ruler: size(s.ruler, d.ruler),
            tick: size(s.tick, d.tick),
            label_room: size(s.label_room, d.label_room),
            gap: size(s.gap, d.gap),
            dot: size(s.dot, d.dot),
            dot_many: size(s.dot_many, d.dot_many),
            bar: size(s.bar, d.bar),
            inset: size(s.inset, d.inset),
            names: s.names.unwrap_or(d.names),
        };
        Ok(())
    }

    /// The lanes not to show, by name. A client's (`client:<name>`) may be one that the recording doesn't have yet.
    pub fn hide(&mut self, lanes: &[String]) -> Result<()> {
        let (mut tracks, mut clients) = (Vec::new(), Vec::new());
        for name in lanes {
            match (name.strip_prefix("client:"), Track::parse(name)) {
                (Some(client), _) => clients.push(client.to_owned()),
                (None, Some(track)) => tracks.push(track),
                (None, None) => return Err(Fault::plain(&Error::Missing(format!("the timeline has no lane {name:?}")))),
            }
        }
        (self.hidden, self.hidden_clients) = (tracks, clients);
        Ok(())
    }

    fn placed(&self, recording: &Recording) -> Vec<Lane> {
        let data = &recording.rows().data;
        let clients = data.tracks().filter(|t| data.client(*t).is_some_and(|c| self.hidden_clients.contains(&c.name)));
        let hidden: Vec<_> = self.hidden.iter().copied().chain(clients).collect();
        lanes::layout_of(data, &hidden, self.theme.gap)
    }

    /// `[{name, label, y, height}]`: the lanes that are shown, from the ruler's top.
    pub fn lanes(&self, recording: &Recording) -> String {
        let data = &recording.rows().data;
        let place = |l: Lane| Placed {
            name: data.lane_name(l.track),
            label: data.lane_label(l.track),
            y: (self.theme.ruler + l.y).into(),
            height: l.h.into(),
        };
        json(&self.placed(recording).into_iter().map(place).collect::<Vec<_>>())
    }

    /// How high the ruler and the lanes are.
    pub fn height(&self, recording: &Recording) -> f32 {
        list::height(&self.placed(recording), &self.theme)
    }

    // ----- the span on screen

    pub fn view(&self) -> &View {
        &self.view
    }

    pub fn view_mut(&mut self) -> &mut View {
        &mut self.view
    }

    /// Takes the recording's length after it has grown. A view of all of it stays one.
    pub fn resize(&mut self, recording: &Recording) {
        self.view.set_duration(recording.cursor().duration_ns());
    }

    /// Brings `t_ns` on screen; whether the view moved.
    pub fn reveal(&mut self, t_ns: u64) -> bool {
        let before = self.view;
        self.view.reveal(t_ns);
        before != self.view
    }

    /// What a press from `from_x` now at `x` does: one time to seek to, or the two of a range.
    pub fn press(&self, from_x: f32, x: f32, scrub: bool) -> Vec<f64> {
        match lanes::press(&self.view, from_x, x, scrub) {
            Press::Seek(t) => vec![t as f64],
            Press::Select(a, b) => vec![a as f64, b as f64],
        }
    }

    // ----- painting

    /// What lies still, as [`pack`] writes it. Draw it again only when the view, the lanes or the rows change.
    pub fn draw(&mut self, recording: &Recording) -> Vec<f32> {
        let lanes = self.placed(recording);
        self.list.draw(&self.view, &recording.rows().data, &lanes, &self.theme);
        self.texts = pack::texts(&self.list);
        pack::shapes(&self.list)
    }

    /// The texts of the last [`Timeline::draw`], a line each.
    pub fn texts(&self) -> &str {
        &self.texts
    }

    /// What moves over it: the selected range, the line under the pointer and the playhead. It has no text.
    pub fn draw_over(&mut self, recording: &Recording, pointer: Option<f32>) -> Vec<f32> {
        let cursor = recording.cursor();
        let pointer = pointer.filter(|x| (0.0..=self.view.width()).contains(x));
        let over = Over { t_ns: cursor.t_ns, range: cursor.range, pointer };
        let lanes = self.placed(recording);
        self.over.draw_over(&self.view, &over, &lanes, &self.theme);
        pack::shapes(&self.over)
    }

    /// `[x0, x1, y, height]` of a row: from its start to its end, off the canvas when its time is, and the part of its lane
    /// that it is drawn in, `y` from the ruler's top. Empty when it isn't drawn: its lane is hidden or none of the
    /// timeline's, or there is no such row.
    pub fn place_of(&self, recording: &Recording, lane: &str, row: usize) -> Result<Vec<f32>> {
        let track = match recording.lane(lane)? {
            rows::Lane::Track(track) => Some(track),
            rows::Lane::Client(i) => u8::try_from(i).ok().map(Track::Client),
            rows::Lane::State => None,
        };
        let Some(track) = track else { return Ok(Vec::new()) };
        let placed = self.placed(recording).into_iter().find(|l| l.track == track);
        let (Some(lane), Some(spot)) = (placed, recording.rows().spot(track, row)) else { return Ok(Vec::new()) };
        let height = lane.h / spot.rows as f32;
        let y = self.theme.ruler + lane.y + height * spot.row as f32;
        Ok(vec![self.view.x_of(spot.t), self.view.x_of(spot.end.max(spot.t)), y, height])
    }

    /// `{lane, tNs, text, row}` of what is at a point, `y` from the ruler's top; `None` outside the lanes. `row` is
    /// a number for [`Recording::row`], or null where there is only the time.
    pub fn hit(&self, recording: &Recording, x: f32, y: f32) -> Option<String> {
        let (track, fy) = lanes::lane_at(&self.placed(recording), y - self.theme.ruler)?;
        let rows = recording.rows();
        let hit = lanes::hit(&self.view, &rows.data, track, x, fy);
        let row = match &hit.target {
            Target::Time => None,
            Target::Row(_, row) | Target::Attachment(row) => Some(*row),
            Target::Logs { .. } => rows.nearest(rows::Lane::Track(track), hit.t),
            Target::Sample(metric) => rows.nearest_sample(metric, hit.t),
        };
        Some(json(&Under { lane: rows.data.lane_name(track), t_ns: hit.t, text: &hit.text, row }))
    }
}

#[cfg(test)]
mod tests;
