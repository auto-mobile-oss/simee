//! `scene_record`: a scene timeline rendered to a video, in software, with no window and no GPU
//! (docs/research/3d-capture.md, gap 4, the software path). The plan is `scene_play`'s
//! (`sim_core::scene::timeline`), but the clock is the take's own: frame `i` is at `i / fps`,
//! each edit is applied at its planned time and eased as the window eases it
//! (`sim_core::scene::record::Track`), and each frame is `scene_render`'s picture of that moment
//! (`sim_core::scene::raster`). So a take is a function of its script, the scene it starts from and
//! the device, and renders the same however slowly the host draws it.
//!
//! The frames go to H.264 (`sim_encode::offline`: VideoToolbox or OpenH264) in a fragmented MP4
//! (`sim_core::fmp4`), and, with `frames_dir`, to a PNG sequence. Frames draw in parallel, a batch
//! at a time, and encode in order. The process's own scene isn't touched: the take starts from it
//! and moves a copy.
//!
//! The screen shows: nothing (`synthetic`, dark glass), the device's screen as it is when the take
//! starts (`live`), or a recording's frames at the take's times (`{"recording": id}`, the frame at
//! or before each time as `recording_frame` finds it), for a recording of this device.
//!
//! A task for a client that has them (`tools::LONG_RUNNING`); one take at a time per process.
//! `scene_record {status: true}` says how far it is, and `{stop: true}` (or canceling the task)
//! ends it at the next batch, keeping the frames already written.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::{Value, json};
use sim_core::fmp4::{Fmp4Muxer, Sample, TIMESCALE};
use sim_core::frame::Frame;
use sim_core::platform::Platform;
use sim_core::scene::describe::{self, Ask};
use sim_core::scene::record::{self, Pose, Track};
use sim_core::scene::{Edit, timeline};
use sim_encode::offline::{self, RgbaEncoder};

use crate::methods::Session;
use crate::params::opt_bool;

/// A keyframe at least this often, seconds.
const KEYFRAME_SECS: u32 = 2;
/// Most threads that draw frames at once.
const MAX_THREADS: usize = 8;

/// The take in progress: one per process.
#[derive(Clone, Debug, PartialEq)]
struct Run {
    id: u64,
    name: String,
    frames: u64,
    done: u64,
    stop: bool,
}

static RUN: Mutex<Option<Run>> = Mutex::new(None);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn run_lock() -> MutexGuard<'static, Option<Run>> {
    RUN.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Where the screen's picture comes from.
#[derive(Clone, Debug, PartialEq)]
enum Source {
    Synthetic,
    Live,
    Recording { id: String, from_ns: u64 },
}

impl Source {
    fn name(&self) -> &'static str {
        match self {
            Source::Synthetic => "synthetic",
            Source::Live => "live",
            Source::Recording { .. } => "recording",
        }
    }
}

/// What the call asks of the output.
#[derive(Clone, Debug, PartialEq)]
struct Output {
    path: Option<String>,
    frames_dir: Option<String>,
    fps: u32,
    size: (u32, u32),
}

fn source_of(p: &Value) -> Result<Source, String> {
    match p.get("source") {
        None | Some(Value::Null) => Ok(Source::Synthetic),
        Some(Value::String(s)) => match s.as_str() {
            "synthetic" => Ok(Source::Synthetic),
            "live" => Ok(Source::Live),
            "perform" => Err("`source` \"perform\" (record a take while performing the steps) isn't built yet".into()),
            other => Err(format!("unknown `source` \"{other}\"; it is \"synthetic\", \"live\" or {{\"recording\": <id>}}")),
        },
        Some(Value::Object(o)) => {
            if let Some(k) = o.keys().find(|k| !matches!(k.as_str(), "recording" | "from_ms")) {
                return Err(format!("`source` has no `{k}`; it takes `recording` and `from_ms`"));
            }
            let id =
                o.get("recording").and_then(Value::as_str).filter(|s| !s.is_empty()).ok_or("`source.recording` is a recording's id")?;
            if id == "perform" {
                return Err("`source` {\"recording\": \"perform\"} (perform, then render) isn't built yet".into());
            }
            let from_ms = match o.get("from_ms") {
                None | Some(Value::Null) => 0,
                Some(v) => v.as_u64().ok_or("`source.from_ms` must be a whole number of milliseconds")?,
            };
            Ok(Source::Recording { id: id.to_owned(), from_ns: from_ms.saturating_mul(1_000_000) })
        }
        Some(v) => Err(format!("`source` must be a string or an object, not {v}")),
    }
}

fn output_of(p: &Value) -> Result<Output, String> {
    let o = match p.get("output") {
        None | Some(Value::Null) => return Err("give `output`: {path: \"take.mp4\"} and/or {frames_dir: \"frames\"}".into()),
        Some(Value::Object(o)) => o,
        Some(v) => return Err(format!("`output` must be an object, not {v}")),
    };
    if let Some(k) = o.keys().find(|k| !matches!(k.as_str(), "path" | "frames_dir" | "fps" | "width" | "height" | "renderer")) {
        return Err(format!("`output` has no `{k}`; it takes `path`, `frames_dir`, `fps`, `width`, `height` and `renderer`"));
    }
    let text = |k: &str| -> Result<Option<String>, String> {
        match o.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) if !s.is_empty() => Ok(Some(s.clone())),
            Some(v) => Err(format!("`output.{k}` must be a non-empty string, not {v}")),
        }
    };
    let whole = |k: &str| -> Result<Option<u64>, String> {
        match o.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => v.as_u64().map(Some).ok_or_else(|| format!("`output.{k}` must be a whole number, not {v}")),
        }
    };
    match text("renderer")?.as_deref() {
        None | Some("auto" | "software") => {}
        Some("gpu") => {
            return Err(
                "`output.renderer` \"gpu\" needs the window's process and isn't built yet; \"auto\" and \"software\" render in software"
                    .into(),
            );
        }
        Some(other) => return Err(format!("unknown `output.renderer` \"{other}\"; it is auto, gpu or software")),
    }
    let (path, frames_dir) = (text("path")?, text("frames_dir")?);
    if path.is_none() && frames_dir.is_none() {
        return Err("`output` needs a `path` (an .mp4) or a `frames_dir` (PNGs), or both".into());
    }
    let fps = whole("fps")?.unwrap_or(u64::from(record::DEFAULT_FPS));
    if !(1..=u64::from(record::MAX_FPS)).contains(&fps) {
        return Err(format!("`output.fps` is 1 to {}, not {fps}", record::MAX_FPS));
    }
    let (w, h) = describe::size(whole("width")?, whole("height")?)
        .map_err(|e| e.replace("`width`", "`output.width`").replace("`height`", "`output.height`"))?;
    // 4:2:0 video has an even size.
    Ok(Output { path, frames_dir, fps: fps as u32, size: (w & !1, h & !1) })
}

pub(crate) fn call(s: &mut Session, p: &Value) -> Result<Value, String> {
    if opt_bool(p, "status")?.unwrap_or(false) {
        return Ok(match run_lock().as_ref() {
            None => json!({"running": false}),
            Some(r) => json!({"running": true, "name": r.name, "frames": r.frames, "done": r.done, "stopping": r.stop}),
        });
    }
    if opt_bool(p, "stop")?.unwrap_or(false) {
        return Ok(match run_lock().as_mut() {
            None => json!({"running": false, "stopped": false}),
            Some(r) => {
                r.stop = true;
                json!({"running": true, "stopped": true, "name": r.name})
            }
        });
    }
    let (platform, device) = crate::methods::resolve(s, p)?;
    let plan = crate::scene_play::plan_of(p)?;
    let out = output_of(p)?;
    let source = source_of(p)?;
    let frames = record::frame_count(plan.total_ms, out.fps);
    if frames > record::MAX_FRAMES {
        return Err(format!(
            "{} s at {} fps is {frames} frames, over the {} a take may have: shorten the script or lower `output.fps`",
            plan.total_ms as f64 / 1000.0,
            out.fps,
            record::MAX_FRAMES
        ));
    }
    let mut warnings = Vec::new();
    let take = Take::new(s, p, platform, &device, &plan, &source, out.size, &mut warnings)?;
    let mut answer = json!({
        "device": device, "name": plan.name, "steps": plan.steps, "frames": frames, "fps": out.fps, "duration_ms": plan.total_ms,
        "width": out.size.0, "height": out.size.1, "renderer": "software", "source": source.name(),
    });
    if opt_bool(p, "dry_run")?.unwrap_or(false) {
        answer["state"] = json!("planned");
        answer["encoder"] = json!(offline::available());
        answer["warnings"] = json!(warnings);
        return Ok(answer);
    }
    if out.path.is_some() && !offline::available() {
        return Err(
            "unsupported: this build has no H.264 encoder for an .mp4 (macOS has one; Linux and Windows need the `openh264` feature): \
                    give `output.frames_dir` for a PNG sequence"
                .into(),
        );
    }
    let id = {
        let mut g = run_lock();
        if g.as_ref().is_some_and(|r| !r.stop) {
            return Err("a scene_record is running: `scene_record {stop: true}` ends it".into());
        }
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        *g = Some(Run { id, name: plan.name.clone(), frames, done: 0, stop: false });
        id
    };
    let result = render(s, take, &out, &source, id, frames, &mut warnings);
    let mut g = run_lock();
    if g.as_ref().is_some_and(|r| r.id == id) {
        *g = None;
    }
    let done = result?;
    answer["state"] = json!(if done.rendered == frames { "finished" } else { "stopped" });
    answer["rendered"] = json!(done.rendered);
    if let Some(path) = &out.path
        && done.rendered == frames
    {
        answer["path"] = json!(path);
        answer["bytes"] = json!(done.bytes);
    }
    if let Some(dir) = &out.frames_dir {
        answer["frames_dir"] = json!(dir);
    }
    answer["warnings"] = json!(warnings);
    Ok(answer)
}

/// What a take is made of, gathered before the first frame.
struct Take {
    ask: Ask,
    track: Track,
    /// The plan's edits in time order: milliseconds from the start, and the change.
    edits: Vec<(u64, Edit)>,
    /// A screen picture every frame shows, for `live`.
    still: Option<Arc<Frame>>,
}

impl Take {
    #[allow(clippy::too_many_arguments)]
    fn new(
        s: &mut Session,
        p: &Value,
        platform: Platform,
        device: &str,
        plan: &timeline::Plan,
        source: &Source,
        size: (u32, u32),
        warnings: &mut Vec<String>,
    ) -> Result<Take, String> {
        let body = crate::finish::device_body(s, platform, device, p)?.ok_or_else(|| format!("no 3D body for `{device}`"))?;
        let choice = crate::finish::store().and_then(|st| st.read(device)).unwrap_or(sim_core::finish::Choice::Default);
        let finish = sim_core::finish::resolve(&body, &choice).unwrap_or(body.finish);
        let scene = crate::scene::snapshot();
        // The step devices, as the dispatcher would resolve each (a name or `booted`).
        let mut resolved = std::collections::BTreeMap::new();
        for raw in plan.devices() {
            let ask = json!({"device": raw, "platform": p.get("platform"), "set": p.get("set")});
            let (_, id) = crate::methods::resolve(s, &ask).map_err(|e| format!("script device `{raw}`: {e}"))?;
            resolved.insert(raw, id);
        }
        let mut edits = Vec::with_capacity(plan.actions.len());
        let mut elsewhere = std::collections::BTreeSet::new();
        for a in &plan.actions {
            let at = |m: String| format!("step {}: {m}", a.step + 1);
            let mut e = crate::scene::edit(&a.params).map_err(at)?;
            e.device = a.params["device"].as_str().and_then(|d| resolved.get(d)).cloned();
            let drawn = e.device.as_deref() == Some(device);
            if drawn && let Some(h) = e.hinge {
                describe::hinge(&body, Some(f64::from(h))).map_err(at)?;
            } else if !drawn && e.device.is_some() {
                elsewhere.insert(a.step + 1);
            }
            edits.push((a.at_ms, e));
        }
        if !elsewhere.is_empty() {
            let steps: Vec<String> = elsewhere.iter().map(usize::to_string).collect();
            warnings.push(format!("steps {} turn or fold another device; a take draws only {device}", steps.join(", ")));
        }
        let mut ask =
            Ask { body: body.clone(), finish, pose: scene.camera, turn: scene.turn(device), size, shown: None, hinge: None, angles: None };
        let on = json!({"device": device, "platform": platform, "set": p.get("set")});
        let mut still = None;
        match source {
            Source::Synthetic => {}
            Source::Live => match crate::scene_view::screen_frame(s, platform, device, p) {
                (Some(f), _) => {
                    ask.shown = crate::scene_view::shown(s, &on).or(Some((f.width, f.height)));
                    still = Some(Arc::new(f));
                }
                (None, why) => warnings.push(format!("`live` has no screen to show: {}; drawn as dark glass", why.unwrap_or_default())),
            },
            Source::Recording { id, from_ns } => {
                let manifest = crate::methods::dispatch(s, "recording", &json!({"id": id}))?;
                if manifest["device"]["id"].as_str().is_some_and(|d| d != device) {
                    return Err(format!(
                        "recording {id} is of {}, not {device}: a take shows its own device's frames",
                        manifest["device"]["id"].as_str().unwrap_or("another device")
                    ));
                }
                let first = recording_frame(s, id, *from_ns)?;
                ask.shown = Some((first.width, first.height));
            }
        }
        // Where a foldable's hinge rests, which its first hinge motion sets off from.
        let rest = if body.fold.is_some() { Some(describe::solve(&ask)?.placement.hinge) } else { None };
        let track = Track::new(scene, device, rest);
        Ok(Take { ask, track, edits, still })
    }
}

/// The recording's frame at or before `t_ns` on its clock.
fn recording_frame(s: &mut Session, id: &str, t_ns: u64) -> Result<Frame, String> {
    let shot = crate::methods::dispatch(s, "recording_frame", &json!({"id": id, "t_ns": t_ns}))?;
    crate::scene_view::decode(&shot)
}

/// One frame drawn, and its PNG when the take writes them.
type Drawn = Result<(Frame, Option<Vec<u8>>), String>;

/// What a take wrote.
struct Done {
    rendered: u64,
    bytes: u64,
}

#[allow(clippy::too_many_arguments)]
fn render(
    s: &mut Session,
    mut take: Take,
    out: &Output,
    source: &Source,
    id: u64,
    frames: u64,
    warnings: &mut Vec<String>,
) -> Result<Done, String> {
    if let Some(dir) = &out.frames_dir {
        std::fs::create_dir_all(dir).map_err(|e| format!("`output.frames_dir` {dir}: {e}"))?;
    }
    // Every pose first: the track is cheap and sequential, the pictures are what take time.
    let mut poses: Vec<Pose> = Vec::with_capacity(frames as usize);
    let mut next = 0;
    for i in 0..frames {
        let ms = record::frame_ms(i, out.fps);
        while next < take.edits.len() && take.edits[next].0 <= ms {
            let (at, e) = &take.edits[next];
            take.track.apply(e, *at as f64 / 1000.0).map_err(|m| format!("at {at} ms: {m}"))?;
            next += 1;
        }
        poses.push(take.track.pose(ms as f64 / 1000.0));
    }
    let mut encoder = match &out.path {
        Some(_) => Some(RgbaEncoder::new(out.size, out.fps, out.fps * KEYFRAME_SECS).map_err(|e| e.to_string())?),
        None => None,
    };
    let mut samples: Vec<(Vec<u8>, u64, bool)> = Vec::new();
    let mut dropped = 0u64;
    let threads = std::thread::available_parallelism().map_or(2, usize::from).clamp(1, MAX_THREADS);
    let mut rendered = 0u64;
    for batch in poses.chunks(threads).enumerate().map(|(n, c)| (n * threads, c)) {
        let (first, chunk) = batch;
        if crate::progress::call_canceled() || !run_lock().as_ref().is_some_and(|r| r.id == id && !r.stop) {
            break;
        }
        let mut screens: Vec<Option<Arc<Frame>>> = Vec::with_capacity(chunk.len());
        for k in 0..chunk.len() {
            screens.push(match source {
                Source::Synthetic => None,
                Source::Live => take.still.clone(),
                Source::Recording { id: rec, from_ns } => {
                    let t = from_ns + record::frame_ms((first + k) as u64, out.fps) * 1_000_000;
                    Some(Arc::new(recording_frame(s, rec, t)?))
                }
            });
        }
        let ask = &take.ask;
        let png = out.frames_dir.is_some();
        let drawn: Vec<Drawn> = std::thread::scope(|scope| {
            let jobs: Vec<_> = chunk
                .iter()
                .zip(&screens)
                .map(|(pose, screen)| {
                    scope.spawn(move || {
                        let mut a = ask.clone();
                        a.hinge = pose.hinge;
                        let solved = describe::solve_with(&a, pose.camera, pose.turn)?;
                        let picture = describe::render(&a, &solved, screen.as_deref(), false);
                        let png = if png { Some(sim_core::frame::encode_png(&picture)?) } else { None };
                        Ok((picture, png))
                    })
                })
                .collect();
            jobs.into_iter().map(|j| j.join().unwrap_or_else(|_| Err("a frame's drawing panicked".into()))).collect()
        });
        for (k, frame) in drawn.into_iter().enumerate() {
            let index = (first + k) as u64;
            let (picture, png) = frame.map_err(|e| format!("frame {index}: {e}"))?;
            if let (Some(dir), Some(png)) = (&out.frames_dir, png) {
                let file = std::path::Path::new(dir).join(format!("frame-{:06}.png", index + 1));
                std::fs::write(&file, png).map_err(|e| sim_core::screenshot::write_error(&file, &e))?;
            }
            if let Some(enc) = &mut encoder {
                let pts_ns = index * 1_000_000_000 / u64::from(out.fps);
                let keyframe = index.is_multiple_of(u64::from(out.fps * KEYFRAME_SECS));
                let units = enc
                    .encode(&picture.rgba, out.size, Duration::from_nanos(pts_ns), keyframe)
                    .map_err(|e| format!("frame {index}: {e}"))?;
                dropped += u64::from(units.is_empty());
                samples.extend(units.into_iter().map(|u| (u.data, u.pts.as_nanos() as u64, u.keyframe)));
            }
            rendered += 1;
        }
        if let Some(r) = run_lock().as_mut().filter(|r| r.id == id) {
            r.done = rendered;
        }
        crate::progress::call_step("rendering", rendered, frames, format!("frame {rendered} of {frames}"));
    }
    let mut bytes = 0;
    if rendered == frames
        && let (Some(path), Some(enc)) = (&out.path, &encoder)
    {
        let file = mux(enc, out.size, &samples)?;
        bytes = file.len() as u64;
        std::fs::write(path, &file).map_err(|e| sim_core::screenshot::write_error(std::path::Path::new(path), &e))?;
    }
    if dropped > 0 {
        warnings.push(format!("the encoder dropped {dropped} of {frames} frames"));
    }
    Ok(Done { rendered, bytes })
}

/// The samples as one fragmented MP4: the init segment, then a fragment per keyframe's run.
fn mux(enc: &RgbaEncoder, (w, h): (u32, u32), samples: &[(Vec<u8>, u64, bool)]) -> Result<Vec<u8>, String> {
    let (sps, pps) = enc.parameter_sets().ok_or("the encoder produced no parameter sets")?;
    let mut mux = Fmp4Muxer::new(u16::try_from(w).map_err(|e| e.to_string())?, u16::try_from(h).map_err(|e| e.to_string())?, TIMESCALE);
    let mut file = mux.init(&sps, &pps).map_err(|e| e.to_string())?;
    let mut start = 0;
    let mut seq = 1;
    while start < samples.len() {
        let end = (start + 1..samples.len()).find(|&i| samples[i].2).unwrap_or(samples.len());
        let run: Vec<Sample<'_>> =
            samples[start..end].iter().map(|(d, pts, key)| Sample { annexb: d, pts_ns: *pts, keyframe: *key }).collect();
        let seg = mux.segment(&run, seq).map_err(|e| format!("fragment {seq}: {e}"))?;
        // A file's fragments need no segment type box: a player reads `moof`s straight after `moov`.
        let media = seg.media;
        let skip = if media.len() >= 8 && &media[4..8] == b"styp" {
            u32::from_be_bytes([media[0], media[1], media[2], media[3]]) as usize
        } else {
            0
        };
        file.extend_from_slice(&media[skip.min(media.len())..]);
        start = end;
        seq += 1;
    }
    Ok(file)
}

#[cfg(test)]
mod tests;
