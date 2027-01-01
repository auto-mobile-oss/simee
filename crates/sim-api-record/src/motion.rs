//! `recording_motion` (#6418): two recordings of the same steps, compared by how the screen's content moved during each
//! step ([`sim_core::motion`]). Two runs of a plan against two builds can end every step on the same screen and still
//! feel different: a list that lags the finger, content that jumps where it used to follow the keyboard.
//!
//! Every frame of each recording goes through the player's decoder ([`RecordingDecoder`]) and is cut down as it comes, so
//! a minute of video takes no memory to speak of. Nothing is written. The answer names times on both recordings'
//! clocks; `recording_frame` shows them.

use serde_json::{Value, json};
use sim_core::motion::{self, Compared, Picture, ROWS, Run, Step, Tolerance};
use sim_recording::playback;
use sim_recording::recording::events::Event;
use sim_recording::recording::touch::{self, Gesture, Kind};

use super::Recorders;
use super::decoder::{RecordingDecoder, host_codec};
use super::export::{max_rows, typed_rows};
use crate::params::need_str;

const MS: i64 = 1_000_000;
/// The longest recording that is read: a plan's steps, not a session.
const MAX_MS: i64 = 10 * 60 * 1000;
/// Frames decoded at a time: as many as the decoder hands over of one call.
const AT_ONCE: usize = 8;
/// One pixel in this many of a row is read: rows are what moves.
const EVERY: usize = 3;

pub fn tolerance(p: &Value) -> Result<Tolerance, String> {
    let d = Tolerance::default();
    let points = match p.get("tolerance_pt").filter(|v| !v.is_null()) {
        None => d.points,
        Some(v) => v.as_f64().filter(|n| (1.0..=500.0).contains(n)).ok_or_else(|| format!("`tolerance_pt` is 1 to 500, not {v}"))?,
    };
    let ms = match p.get("tolerance_ms").filter(|v| !v.is_null()) {
        None => d.ms,
        Some(v) => v.as_i64().filter(|n| (0..=2_000).contains(n)).ok_or_else(|| format!("`tolerance_ms` is 0 to 2000, not {v}"))?,
    };
    Ok(Tolerance { points, ms })
}

impl Recorders {
    pub(super) fn motion(&self, p: &Value) -> Result<Value, String> {
        let t = tolerance(p)?;
        let (before, after) = (need_str(p, "before")?, need_str(p, "after")?);
        if before == after {
            return Err("`before` and `after` are the same recording".into());
        }
        // Each decoder has its own process, so the two run side by side.
        let (a, b) = std::thread::scope(|s| {
            let a = s.spawn(|| self.run_of(before));
            let b = self.run_of(after);
            (a.join().unwrap_or_else(|_| Err("reading the recording failed".into())), b)
        });
        let (a, b) = (a.map_err(|e| format!("{before}: {e}"))?, b.map_err(|e| format!("{after}: {e}"))?);
        Ok(answer(&motion::compare(&a, &b, t)?, t))
    }

    fn run_of(&self, id: &str) -> Result<Run, String> {
        let (device, manifest) = self.read(id)?;
        if manifest.state.is_live() {
            return Err("it is still being recorded".into());
        }
        let dir = self.store.dir(&device, id).map_err(|e| e.to_string())?;
        let video = manifest.video.as_ref().ok_or("the recording has no video")?;
        let screen = manifest
            .device
            .screen
            .as_ref()
            .filter(|s| s.scale > 0.0 && s.height > 0)
            .ok_or("the recording doesn't say how large its screen is")?;
        let pictures = playback::segment_pictures(&dir, &manifest).unwrap_or_else(|_| video.pictures.clone());
        if pictures.windows(2).any(|w| (w[0].width, w[0].height) != (w[1].width, w[1].height)) {
            return Err("unsupported: the screen changed or was turned during the recording, so its content can't be followed".into());
        }
        let (events, cut) = typed_rows::<Event>(&dir.join("events.jsonl"), |v| v["track"] == "input", Clone::clone)?;
        if cut {
            return Err(format!("it has over {} input rows: record the steps alone", max_rows()));
        }
        let index = playback::read_index(&dir, video)?;
        if index.times().last().zip(index.times().first()).is_some_and(|(l, f)| (l.saturating_sub(*f) / MS as u64) as i64 > MAX_MS) {
            return Err(format!("it is over {} minutes long: record the steps alone", MAX_MS / 60_000));
        }
        let mut decoder = RecordingDecoder::open(&dir, video, host_codec())?;
        let mut frames = Vec::with_capacity(index.len());
        for from in (0..index.len()).step_by(AT_ONCE) {
            let to = (from + AT_ONCE).min(index.len()) - 1;
            decoder.decode(&index, from, to, from == 0, &mut |i, f| {
                let t_ms = index.times().get(i).map_or(0, |t| (t / MS as u64) as i64);
                frames.extend(Picture::of_rgba(t_ms, &f.rgba, f.width as usize, f.height as usize, EVERY));
            })?;
        }
        if frames.len() != index.len() {
            return Err(format!("only {} of its {} frames could be read", frames.len(), index.len()));
        }
        // A screen turned on its side is as tall as its picture says.
        let upright = pictures.first().is_none_or(|p| (p.width < p.height) == (screen.width < screen.height));
        let tall = f64::from(if upright { screen.height } else { screen.width });
        let steps = touch::gestures(&events).as_slice().iter().map(|g| step(g, tall)).collect();
        Ok(Run { pictures: frames, steps, height_pt: tall / screen.scale })
    }
}

/// A gesture's path down the screen, `tall` pixels high.
fn step(g: &Gesture, tall: f64) -> Step {
    let t_ms = g.t_ns / MS;
    let until_ms = g.t_ns.saturating_add(g.d_ns) / MS;
    let mut path: Vec<(i64, f64)> = g.path.iter().map(|(t, at)| (g.t_ns.saturating_add(*t) / MS, at[1] / tall)).collect();
    if path.len() < 2 {
        path = vec![(t_ms, g.from[1] / tall), (until_ms, g.to[1] / tall)];
    }
    let what = match g.kind {
        Kind::Tap => "tap",
        Kind::LongPress => "long_press",
        Kind::Swipe => "swipe",
    };
    Step { what: what.into(), t_ms, until_ms, path }
}

fn answer(steps: &[Compared], t: Tolerance) -> Value {
    let first = steps.iter().find(|s| s.divergence.is_some());
    let mut out = json!({"same": first.is_none(), "steps": steps, "tolerance": {"points": t.points, "ms": t.ms}, "rows": ROWS});
    if let Some((s, d)) = first.and_then(|s| Some((s, s.divergence.as_ref()?))) {
        let at = |began: i64| began.saturating_add(d.worst_ms).saturating_mul(MS);
        out["diverged_step"] = json!(s.step);
        // What recording_frame takes, for a look at both.
        out["frames"] = json!({"before_t_ns": at(s.began_ms.0), "after_t_ns": at(s.began_ms.1)});
    }
    out
}

#[cfg(test)]
#[path = "motion_tests.rs"]
mod tests;
