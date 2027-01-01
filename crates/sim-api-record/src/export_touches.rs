//! `touches` of `recording_export` (#6420), for `mp4` and `webm`: the rings and trails the player draws over
//! a recording ([`sim_recording::recording::touch`]), drawn into the exported video. The recording never changes.
//!
//! The host's ffmpeg decodes, composes and encodes; simee sends it the marks as transparent frames on its
//! standard input ([`sim_core::raw_mkv`]), each with its own time. A recording has a frame only when the
//! screen changed, and a ring fades over a still screen, so [`filter`] makes a frame at every time either of
//! the two has one: the recording's own frames keep their times, and [`FPS`] more a second come only while a
//! mark is on the screen. The canvas is the marks' color everywhere with an opacity that varies, so a mark's
//! edge blends to nothing else.
//!
//! Only taps, long presses, swipes and drags are read: typed text and keys have no place and are never drawn.

use std::io::{self, Write};

use sim_core::color;
use sim_core::highlight::{self, Canvas, Color, Order};
use sim_core::raw_mkv;
use sim_recording::playback::picture_at;
use sim_recording::recording::events::Event;
use sim_recording::recording::manifest::Picture;
use sim_recording::recording::touch::{self, Gestures, Mark, Screens, Style};

use super::export::{Job, max_rows, typed_rows};

/// How often a mark is drawn again while it moves or fades.
const FPS: u64 = 60;

const MS: u64 = 1_000_000;

/// The input events that have a mark.
const KINDS: [&str; 3] = ["tap", "swipe", "touch"];

/// The marks of an export.
pub(super) struct Touches {
    style: Style,
    gestures: Gestures,
    screens: Screens,
    /// The range has a gesture.
    any: bool,
    /// More rows than an export reads.
    cut: bool,
}

/// The video the marks go over: its frames' size, where the device's picture lies in them over time, and
/// which part of the recording it is.
pub(super) struct Over {
    pub(super) size: (u32, u32),
    pub(super) pictures: Vec<Picture>,
    pub(super) start_ns: u64,
    pub(super) duration_ns: u64,
    /// The video's colors, which the marks are converted to.
    pub(super) color: color::Color,
}

impl Touches {
    /// The gestures of `job`'s range; `None` without `touches`.
    pub(super) fn of(job: &Job<'_>) -> Result<Option<Touches>, String> {
        let Some(style) = job.touches else { return Ok(None) };
        let fade = i64::from(style.fade_ms) * MS as i64;
        let (from, to) = job.range.unwrap_or((i64::MIN, i64::MAX));
        // A swipe's length may be in its arguments alone, so what began long before the range is read too.
        let wanted = |v: &serde_json::Value| {
            v["track"] == "input" && v["type"].as_str().is_some_and(|k| KINDS.contains(&k)) && v["t"].as_i64().is_some_and(|t| t < to)
        };
        let (events, cut) = typed_rows::<Event>(&job.dir.join("events.jsonl"), wanted, Clone::clone)?;
        let gestures = touch::gestures(&events);
        let seen = |g: &touch::Gesture| g.t_ns < to && g.t_ns.saturating_add(g.d_ns).saturating_add(fade) > from;
        let any = gestures.as_slice().iter().any(seen);
        Ok(Some(Touches { style, gestures, screens: Screens::of(job.manifest), any, cut }))
    }

    /// Whether there is anything to draw in `over`; `warnings` says why not. Without, the video is exported
    /// as if `touches` weren't asked for.
    pub(super) fn drawn_in(&self, over: &Over, warnings: &mut Vec<String>) -> bool {
        if self.cut {
            warnings.push(format!("truncated:events: only the touches of the first {} input rows are drawn", max_rows()));
        }
        if !self.any {
            warnings.push("touches_none: the recording has no tap, swipe or drag in the range, so none is drawn".into());
            return false;
        }
        let placed = self.screens.place(over.pictures.first(), over.size).is_some();
        if !placed {
            warnings.push(
                "touches_unplaced: the recording doesn't say how large the screen is that its video was scaled from (simee didn't note it then), so none is drawn"
                    .into(),
            );
        }
        placed
    }

    /// The marks at `t_ns` on the recording clock.
    fn marks(&self, t_ns: u64) -> Vec<Mark> {
        self.gestures.marks(&self.style, i64::try_from(t_ns).unwrap_or(i64::MAX))
    }

    /// The times, in the export's milliseconds, at which the marks change: each gesture's from its start
    /// until it has faded, one blank after, 0 and the last millisecond (which makes the last frame stand
    /// to the end).
    fn times(&self, over: &Over) -> Vec<u32> {
        let last = (over.duration_ns / MS).saturating_sub(1);
        let fade = u64::from(self.style.fade_ms) * MS;
        let mut out = vec![0];
        // How far the grid was laid, by gestures in the order they began: overlapping ones add nothing.
        let mut laid = 0;
        for g in self.gestures.as_slice() {
            let begins = u64::try_from(g.t_ns).unwrap_or(0);
            let ends = begins.saturating_add(u64::try_from(g.d_ns).unwrap_or(0)).saturating_add(fade);
            if ends <= over.start_ns {
                continue;
            }
            // Rounded up: at the whole millisecond the finger is down.
            let at = |t: u64| t.saturating_sub(over.start_ns).div_ceil(MS).min(last);
            let from = at(begins).max(laid);
            out.extend([at(begins), at(ends)]);
            out.extend((from * FPS / 1000 + 1..).map(|k| (k * 1000).div_ceil(FPS)).take_while(|t| *t < at(ends)));
            laid = laid.max(at(ends));
        }
        out.push(last);
        out.sort_unstable();
        out.dedup();
        out.into_iter().filter_map(|t| u32::try_from(t).ok()).collect()
    }

    /// Draws the marks at `t_ms` of `over` on `pixels`, which [`Touches::clear`] cleared.
    fn draw(&self, over: &Over, marks: &[Mark], t_ms: u32, pixels: &mut [u8]) -> Result<(), String> {
        let (width, height) = over.size;
        let t_ns = over.start_ns.saturating_add(u64::from(t_ms) * MS);
        let Some(place) = self.screens.place(picture_at(&over.pictures, t_ns), over.size) else { return Ok(()) };
        let mut canvas = Canvas { width, height, pixels, order: Order::Rgba };
        let [r, g, b] = self.style.color;
        let color = |alpha: f32| Color([r, g, b, (alpha * 255.0).round() as u8]);
        for mark in marks {
            let s = place.strokes(mark, width);
            highlight::stroke_line(&mut canvas, &s.trail, s.trail_width, color(s.trail_alpha))?;
            highlight::stroke_line(&mut canvas, &s.ring, s.ring_width, color(s.ring_alpha))?;
        }
        Ok(())
    }

    fn clear(&self, pixels: &mut [u8]) {
        let [r, g, b] = self.style.color;
        pixels.as_chunks_mut::<4>().0.fill([r, g, b, 0]);
    }

    /// Writes the marks over `over` as the stream [`filter`] reads.
    pub(super) fn write(&self, over: &Over, out: &mut dyn Write) -> io::Result<()> {
        let (width, height) = over.size;
        let mut pixels = vec![0; highlight::canvas_len(width, height).map_err(io::Error::other)?];
        self.clear(&mut pixels);
        out.write_all(&raw_mkv::header(width, height))?;
        let times = self.times(over);
        let mut shown: Option<Vec<Mark>> = None;
        for (i, &t_ms) in times.iter().enumerate() {
            let marks = self.marks(over.start_ns.saturating_add(u64::from(t_ms) * MS));
            // A finger that rests, or nothing: the last frame stands.
            if i + 1 < times.len() && shown.as_ref() == Some(&marks) {
                continue;
            }
            if shown.is_some_and(|s| !s.is_empty()) {
                self.clear(&mut pixels);
            }
            self.draw(over, &marks, t_ms, &mut pixels).map_err(io::Error::other)?;
            out.write_all(&raw_mkv::frame_header(pixels.len(), t_ms))?;
            out.write_all(&pixels)?;
            shown = Some(marks);
        }
        out.flush()
    }
}

/// The marks' input to ffmpeg, after the video's.
pub(super) const INPUT: [&str; 4] = ["-f", "matroska", "-i", "pipe:0"];

/// ffmpeg's filter from the video (input 0, of `color`) and the marks (input `marks`) to `[v]`. `streamselect`
/// hands on the video's frame at every time either has one, and `overlay` draws on it. Both inputs say the same
/// colors, or ffmpeg would convert one on the way.
pub(super) fn filter(marks: usize, color: color::Color) -> String {
    let (label, from_rgba) = (color.ffmpeg_label(), color.ffmpeg_from_rgba());
    format!(
        "[{marks}:v:0]{from_rgba},{label},split[times][marks];[times]format=yuv420p[ticks];[0:v:0]{label}[told];\
         [told][ticks]streamselect=inputs=2:map=0[video];[video][marks]overlay=format=yuv420,format=yuv420p[v]"
    )
}

/// Ends the last frame with the export: it would keep the time the recording's own frame stood for.
pub(super) fn end(duration_ns: u64) -> [String; 2] {
    ["-bsf:v".into(), format!("setts=duration=max(1\\,min(DURATION\\,{}/TB-PTS))", super::export_webm::secs(duration_ns))]
}
