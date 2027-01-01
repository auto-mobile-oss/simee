//! `scene_record`: a scene timeline rendered to a video, in software with no window and no GPU
//! (docs/research/3d-capture.md, gap 4, the software path) or on the GPU renderer a process
//! registers (`scene_renderer`, #3888: `output.renderer` is `auto`, `gpu` or `software`). The plan is `scene_play`'s
//! (`sim_body::scene::timeline`), but the clock is the take's own: frame `i` is at `i / fps`,
//! each edit is applied at its planned time over its own duration and ease
//! (`sim_body::scene::record::Track`, which moves as the desktop window does, #2309), and each frame is `scene_render`'s picture of that moment
//! (`sim_body::scene::raster`, or the GPU renderer's). So a take is a function of its script, the scene it starts from and
//! the device, and renders the same however slowly the host draws it.
//!
//! The frames go to H.264 (`sim_encode::offline`: VideoToolbox or OpenH264) in a fragmented MP4,
//! or, for a master, to ProRes 4444 in a `.mov` (`sim_encode::prores`, from the 16-bit picture, on every host)
//! (`sim_recording::fmp4`), and, with `frames_dir`, to a PNG sequence. Frames draw in parallel, a batch
//! at a time, and encode in order. The MP4 streams: each keyframe's run goes to the file as the
//! next keyframe arrives, so a take holds at most one run of encoded frames ([`Mp4Sink`]), and
//! the file is written beside `path` and moved there only once the take finishes. The process's own scene isn't touched: the take starts from it
//! and moves a copy.
//!
//! The screen shows: nothing (`synthetic`, dark glass), the device's screen as it is when the take
//! starts (`live`), or a recording's frames at the take's times (`{"recording": id}`, the frame at
//! or before each time as `recording_frame` finds it), for a recording of this device. A foldable's
//! folds as it did when it was recorded, each screen with its own picture (`scene_fold`, #6295).
//!
//! A task for a client that has them (`tools::LONG_RUNNING`); one take at a time per process,
//! a stopping one included until it has ended. `scene_record {status: true}` says how far it is,
//! and `{stop: true}` (or canceling the task) ends it at the next batch, keeping the PNGs already
//! written and writing no MP4.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::{Value, json};
use sim_body::scene::describe::{self, Ask};
use sim_body::scene::raster;
use sim_body::scene::record::{self, Pose, Track};
use sim_body::scene::{Edit, timeline};
use sim_core::frame::{Frame, Frame16};
use sim_core::platform::Platform;
use sim_core::renderer::{self, Choice, Needs, Pick, Request};
use sim_encode::AccessUnit;
use sim_encode::mov::MovWriter;
use sim_encode::offline::{self, BITRATE_RANGE, Codec, Rate, RgbaEncoder};
use sim_encode::prores;
use sim_recording::fmp4::{Fmp4Muxer, Sample, TIMESCALE};

use crate::methods::Session;
use crate::params::{opt_bool, shot_path_ready};
use crate::scene_fold::{Shown, Tape};
use crate::scene_renderer::{self, GpuTake, RenderError, TakeSpec};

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

/// Clears the take slot when dropped, so a panic mid-take doesn't leave every later take refused.
/// It only clears its own take (`id`), and declared before the take's sink it runs after the
/// sink has removed its `.part` file.
struct Slot(u64);

impl Drop for Slot {
    fn drop(&mut self) {
        let mut g = run_lock();
        if g.as_ref().is_some_and(|r| r.id == self.0) {
            *g = None;
        }
    }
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
    codec: Codec,
    rate: Rate,
    /// Samples a pixel along each axis; none is the renderer's own (2).
    supersample: Option<u32>,
    /// Bits a PNG channel has: 8 or 16.
    png_depth: u32,
    /// The renderer the call asks for.
    renderer: Request,
}

/// What macOS, which reports no available figure, has free: its free percent of the total.
fn free_of(m: &sim_host::Memory) -> Option<u64> {
    m.free_percent.map(|pct| (m.total_bytes as f64 * pct / 100.0) as u64)
}

/// How many frames are drawn at once.
fn render_threads() -> usize {
    std::thread::available_parallelism().map_or(2, usize::from).clamp(1, MAX_THREADS)
}

/// What the encoder of `codec` holds a pixel at, bytes: its input picture, its YUV copy and its
/// reference frames. The master codecs take 16-bit pictures, so they hold more.
fn encoder_pixel_bytes(codec: Codec) -> u64 {
    match codec {
        Codec::H264 => 8,
        Codec::Hevc10 | Codec::ProRes4444 | Codec::ProRes4444Xq => 16,
    }
}

/// Whether the take fits in `available` bytes of the host's memory (none if unreadable): refused
/// before a frame is drawn, with what it needs and what lowers it.
fn admit_memory_on(out: &Output, available: Option<u64>, gpu: bool) -> Result<(), String> {
    // The GPU renderer draws one frame at a time and doesn't supersample.
    let (threads, supersample) = if gpu { (1, Some(1)) } else { (render_threads(), out.supersample) };
    let video = if out.path.is_some() { encoder_pixel_bytes(out.codec) } else { 0 };
    let peak = record::peak_memory_bytes(out.size, supersample, threads, out.png_depth == 16, video);
    let pixels = u64::from(out.size.0) * u64::from(out.size.1);
    let ss = u64::from(supersample.unwrap_or(raster::DEFAULT_SUPERSAMPLE));
    // Past one band of samples (4 MP) supersampling no longer adds memory, so lowering it won't help.
    let lever = if pixels * ss * ss < raster::BAND_SAMPLES {
        "`output.supersample`, `output.width` and `output.height`"
    } else {
        "`output.width` and `output.height`"
    };
    record::fits_in_memory(peak, available).map_err(|most| {
        format!(
            "this take needs about {} MB of memory ({}x{}, `output.supersample` {}, {} drawn at once) and this host has {} MB it may use: \
             lower {lever}, or close what is running",
            peak >> 20,
            out.size.0,
            out.size.1,
            supersample.unwrap_or(raster::DEFAULT_SUPERSAMPLE),
            threads,
            most >> 20
        )
    })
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
    const KEYS: [&str; 11] =
        ["path", "frames_dir", "fps", "width", "height", "renderer", "codec", "bitrate", "crf", "supersample", "png_depth"];
    if let Some(k) = o.keys().find(|k| !KEYS.contains(&k.as_str())) {
        return Err(format!(
            "`output` has no `{k}`; it takes `path`, `frames_dir`, `fps`, `width`, `height`, `renderer`, `codec`, `bitrate`, `crf`, \
             `supersample` and `png_depth`"
        ));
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
    let renderer = match text("renderer")?.as_deref() {
        None => Request::Auto,
        Some(name) => Request::parse(name).map_err(|e| e.replace("renderer", "`output.renderer`"))?,
    };
    let (path, frames_dir) = (text("path")?, text("frames_dir")?);
    if let Some(other) = path
        .as_deref()
        .and_then(|p| std::path::Path::new(p).extension()?.to_str())
        .filter(|e| !["mp4", "m4v", "mov"].iter().any(|k| k.eq_ignore_ascii_case(e)))
    {
        return Err(format!("`output.path` ends in `.{other}`, but a take is written as MP4: name an .mp4 file"));
    }
    if path.is_none() && frames_dir.is_none() {
        return Err("`output` needs a `path` (an .mp4) or a `frames_dir` (PNGs), or both".into());
    }
    let named = text("codec")?;
    let codec = match &named {
        None => Codec::H264,
        Some(name) => Codec::parse(name).map_err(|e| format!("`output.codec`: {e}"))?,
    };
    let (bitrate, crf) = (whole("bitrate")?, whole("crf")?);
    let rate = match (bitrate, crf) {
        (Some(_), Some(_)) => return Err("`output.bitrate` and `output.crf` both set the quality: give one".into()),
        (Some(bps), None) => match u32::try_from(bps).ok().filter(|b| BITRATE_RANGE.contains(b)) {
            Some(b) => Rate::Bitrate(b),
            None => {
                return Err(format!(
                    "`output.bitrate` is bits per second, {} to {}, not {bps}",
                    BITRATE_RANGE.start(),
                    BITRATE_RANGE.end()
                ));
            }
        },
        (None, Some(q)) => match u8::try_from(q).ok().filter(|q| *q <= sim_encode::MAX_CRF) {
            Some(q) => Rate::Crf(q),
            None => return Err(format!("`output.crf` is 0 (best) to {}, not {q}", sim_encode::MAX_CRF)),
        },
        (None, None) => Rate::Auto,
    };
    if rate != Rate::Auto && codec.prores().is_some() {
        return Err(format!("`output.bitrate` and `output.crf` don't apply to {}: its size follows the picture", codec.name()));
    }
    if rate != Rate::Auto && path.is_none() {
        return Err("`output.bitrate` and `output.crf` set the video's quality: give `output.path` too".into());
    }
    if named.is_some() && path.is_none() {
        return Err("`output.codec` is the video's codec: give `output.path` too (a PNG sequence has no codec)".into());
    }
    if let Some(p) = &path
        && named.is_some()
        && !p.to_ascii_lowercase().ends_with(&format!(".{}", codec.extension()))
    {
        return Err(format!("`output.codec` {} goes in a .{} file; `output.path` is {p}", codec.name(), codec.extension()));
    }
    let supersample = match whole("supersample")? {
        None => None,
        Some(n @ 1..=4) => Some(n as u32),
        Some(n) => return Err(format!("`output.supersample` is 1 to {}, not {n}", raster::MAX_SUPERSAMPLE)),
    };
    let png_depth = match whole("png_depth")? {
        None | Some(8) => 8,
        Some(16) => 16,
        Some(n) => return Err(format!("`output.png_depth` is 8 or 16, not {n}")),
    };
    if png_depth == 16 && frames_dir.is_none() {
        return Err("`output.png_depth` 16 is for a PNG sequence: give `output.frames_dir`".into());
    }
    let fps = whole("fps")?.unwrap_or(u64::from(record::DEFAULT_FPS));
    if !(1..=u64::from(record::MAX_FPS)).contains(&fps) {
        return Err(format!("`output.fps` is 1 to {}, not {fps}", record::MAX_FPS));
    }
    let (w, h) = describe::size(whole("width")?, whole("height")?)
        .map_err(|e| e.replace("`width`", "`output.width`").replace("`height`", "`output.height`"))?;
    // 4:2:0 video has an even size.
    Ok(Output { path, frames_dir, fps: fps as u32, size: (w & !1, h & !1), codec, rate, supersample, png_depth, renderer })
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
    record(s, p, platform, &device, &plan, None)
}

/// A body drawn with no device behind it, from the default scene: what `demo_render` records for a
/// synthetic clip (#3605). Its steps name `device` as the one body.
pub(crate) struct Stand {
    pub body: Arc<sim_body::body::Body>,
}

/// The take `p` asks for of `plan` on `device`, or on `stand`'s body when there is no device.
pub(crate) fn record(
    s: &mut Session,
    p: &Value,
    platform: Platform,
    device: &str,
    plan: &timeline::Plan,
    stand: Option<&Stand>,
) -> Result<Value, String> {
    let out = output_of(p)?;
    let source = source_of(p)?;
    if out.renderer == Request::Gpu && scene_renderer::current().is_none() {
        return scene_renderer::hand_off("scene_record", p);
    }
    let frames = record::frame_count(plan.total_ms, out.fps);
    if frames > record::MAX_FRAMES {
        return Err(format!(
            "{} s at {} fps is {frames} frames, over the {} a take may have: shorten the script or lower `output.fps`",
            plan.total_ms as f64 / 1000.0,
            out.fps,
            record::MAX_FRAMES
        ));
    }
    if let Some(path) = &out.path {
        shot_path_ready(path).map_err(|e| format!("`output.path`: {e}"))?;
    }
    if let Some(dir) = &out.frames_dir {
        dir_ready(dir)?;
    }
    let available = sim_host::sample().memory.and_then(|m| m.available_bytes.or(free_of(&m)));
    // A take that may run on the GPU is admitted once the renderer is chosen (it needs less).
    if out.renderer == Request::Software {
        admit_memory_on(&out, available, false)?;
    }
    if out.path.is_some() {
        // Before the dry run's return: it must refuse what the real encode would.
        offline::check_rate(out.rate).map_err(|e| format!("`output.crf`: {e}"))?;
    }
    if out.path.is_some() && out.codec != Codec::H264 {
        out.codec
            .check()
            .map_err(|e| format!("`output.codec`: {e}; give `output.frames_dir` with `png_depth` 16 for a master an editor can import"))?;
    }
    let mut warnings = Vec::new();
    let mut take = Take::new(s, p, platform, device, plan, out.size, stand, &mut warnings)?;
    // Software refuses these before anything else of the take is worked out, as it always has.
    if out.renderer == Request::Software
        && let Some(refused) = take.unsupported.first()
    {
        return Err(refused.clone());
    }
    // Chosen before a picture is read: the recording moves the hinge, never the camera.
    let poses = poses_of(&take, out.fps, frames)?;
    let needs = Needs { f_number: poses.iter().any(|pose| pose.camera.aperture > 0.0), other: None };
    let (pick, note) = match renderer::choose(out.renderer, &scene_renderer::have(), needs)? {
        Choice::Run { pick, note, registered } => {
            // A process with no renderer at all is the CLI's normal state: the note, no warning.
            if let (Some(n), true) = (&note, registered) {
                warnings.push(n.clone());
            }
            (pick, note)
        }
        Choice::HandOff => return scene_renderer::hand_off("scene_record", p),
    };
    if pick == Pick::Software
        && let Some(refused) = take.unsupported.first()
    {
        return Err(refused.clone());
    }
    if out.renderer != Request::Software {
        admit_memory_on(&out, available, pick == Pick::Gpu)?;
    }
    take.show(s, p, &source, &mut warnings)?;
    take.poses = poses_of(&take, out.fps, frames)?;
    let supersample = if pick == Pick::Gpu { 1 } else { out.supersample.unwrap_or(raster::DEFAULT_SUPERSAMPLE) };
    let mut answer = json!({
        "device": device, "name": &plan.name, "steps": plan.steps, "frames": frames, "fps": out.fps, "duration_ms": plan.total_ms,
        "width": out.size.0, "height": out.size.1, "renderer": pick.name(), "source": source.name(),
        "supersample": supersample,
    });
    if let Some(n) = note {
        answer["renderer_note"] = json!(n);
    }
    if out.path.is_some() {
        answer["codec"] = json!(out.codec.name());
        match out.rate {
            Rate::Auto => {}
            Rate::Bitrate(bps) => answer["bitrate"] = json!(bps),
            Rate::Crf(q) => answer["crf"] = json!(q),
        }
    }
    if out.frames_dir.is_some() {
        answer["png_depth"] = json!(out.png_depth);
    }
    if opt_bool(p, "dry_run")?.unwrap_or(false) {
        answer["state"] = json!("planned");
        answer["encoder"] = json!(offline::available());
        answer["warnings"] = json!(warnings);
        return Ok(answer);
    }
    if out.path.is_some() && out.codec == Codec::H264 && !offline::available() {
        return Err(
            "unsupported: this build has no H.264 encoder for an .mp4 (macOS has one; Linux and Windows need the `openh264` feature): \
                    give `output.frames_dir` for a PNG sequence"
                .into(),
        );
    }
    let id = {
        let mut g = run_lock();
        match g.as_ref() {
            Some(r) if r.stop => {
                return Err(format!(
                    "scene_record `{}` is stopping: it ends at its next batch of frames; start this take once \
                     `scene_record {{status: true}}` says none is running",
                    r.name
                ));
            }
            Some(_) => return Err("a scene_record is running: `scene_record {stop: true}` ends it".into()),
            None => {}
        }
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        *g = Some(Run { id, name: plan.name.clone(), frames, done: 0, stop: false });
        id
    };
    let slot = Slot(id);
    let result = render(s, take, pick, &out, id, frames, &mut warnings);
    drop(slot);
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
    device: String,
    platform: Platform,
    /// The scene the take starts from.
    scene: sim_body::scene::Scene,
    /// Where a foldable's hinge rests, which its first hinge motion sets off from.
    rest: Option<f32>,
    /// The plan's edits in time order: milliseconds from the start, and the change.
    edits: Vec<(u64, Edit)>,
    /// A screen picture every frame shows, for `live`.
    still: Option<Arc<Frame>>,
    /// The recording the screens show, and where on its clock the take starts.
    tape: Option<(Tape, u64)>,
    /// The steps the software renderer can't draw, as the refusal for each: the GPU draws them.
    unsupported: Vec<String>,
    /// The `environment` and `device_finish` steps for this device, in time order: milliseconds
    /// from the start, the method and its parameters. Only the GPU renderer draws them.
    changes: Vec<(u64, &'static str, Value)>,
    /// What each frame draws ([`poses_of`]).
    poses: Vec<Pose>,
}

impl Take {
    #[allow(clippy::too_many_arguments)]
    fn new(
        s: &mut Session,
        p: &Value,
        platform: Platform,
        device: &str,
        plan: &timeline::Plan,
        size: (u32, u32),
        stand: Option<&Stand>,
        warnings: &mut Vec<String>,
    ) -> Result<Take, String> {
        let (body, choice, scene) = match stand {
            Some(st) => (st.body.clone(), sim_body::finish::Choice::Default, sim_body::scene::Scene::default()),
            None => (
                crate::finish::device_body(s, platform, device, p)?.ok_or_else(|| format!("no 3D body for `{device}`"))?,
                crate::finish::store().and_then(|st| st.read(device)).unwrap_or(sim_body::finish::Choice::Default),
                crate::scene::snapshot(),
            ),
        };
        let finish = sim_body::finish::resolve(&body, &choice).unwrap_or(body.finish);
        // The step devices, as the dispatcher would resolve each (a name or `booted`).
        let mut resolved = std::collections::BTreeMap::new();
        for raw in plan.devices() {
            let ask = json!({"device": raw, "platform": p.get("platform"), "set": p.get("set")});
            let (_, id) = match stand {
                Some(_) => (platform, raw.clone()),
                None => crate::methods::resolve(s, &ask).map_err(|e| format!("script device `{raw}`: {e}"))?,
            };
            resolved.insert(raw, id);
        }
        let mut edits = Vec::with_capacity(plan.actions.len());
        let mut elsewhere = std::collections::BTreeSet::new();
        let (mut unsupported, mut changes) = (Vec::new(), Vec::new());
        for a in &plan.actions {
            let at = |m: String| format!("step {}: {m}", a.step + 1);
            let mine = a.params["device"].as_str().and_then(|d| resolved.get(d)).is_none_or(|id| id == device);
            if a.method != timeline::SCENE_SET {
                unsupported.push(at(format!(
                    "`{}` isn't drawn by the software renderer: it has no environment, case color or studio light",
                    a.method
                )));
                if mine {
                    changes.push((a.at_ms, a.method, a.params.clone()));
                } else {
                    elsewhere.insert(a.step + 1);
                }
                continue;
            }
            if a.params.get("studio").is_some() {
                unsupported
                    .push(at("`studio` isn't drawn by the software renderer: it has no environment, case color or studio light".into()));
            }
            let mut e = sim_body::scene::Edit::from_params(&a.params).map_err(at)?;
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
        let ask =
            Ask { body: body.clone(), finish, pose: scene.camera, turn: scene.turn(device), size, shown: None, hinge: None, angles: None };
        let device = device.to_owned();
        Ok(Take { ask, device, platform, scene, rest: None, edits, still: None, tape: None, unsupported, changes, poses: Vec::new() })
    }

    /// Reads what the screen shows, once the renderer is chosen.
    fn show(&mut self, s: &mut Session, p: &Value, source: &Source, warnings: &mut Vec<String>) -> Result<(), String> {
        let Take { ask, device, platform, scene, rest, still, tape, .. } = self;
        let on = json!({"device": &*device, "platform": &*platform, "set": p.get("set")});
        match source {
            Source::Synthetic => {}
            Source::Live => match crate::scene_view::screen_frame(s, *platform, device, p) {
                (Some(f), _) => {
                    ask.shown = crate::scene_view::shown(s, &on).or(Some((f.width, f.height)));
                    *still = Some(Arc::new(f));
                }
                (None, why) => warnings.push(format!("`live` has no screen to show: {}; drawn as dark glass", why.unwrap_or_default())),
            },
            Source::Recording { id, from_ns } => {
                let recording = Tape::open(s, id, device, &ask.body, warnings)?;
                let first = recording.frame(s, *from_ns)?;
                ask.shown = Some((first.width, first.height));
                if recording.fold.is_some() {
                    // The angle the scene keeps is the device's now (a hinge drag leaves it): only the script moves a recorded one.
                    scene.hinges.remove(&*device);
                }
                *tape = Some((recording, *from_ns));
            }
        }
        *rest = if ask.body.fold.is_some() { Some(describe::solve(ask)?.placement.hinge) } else { None };
        Ok(())
    }
}

/// Every frame's pose, in order: the track is cheap and sequential, the pictures are what take time.
fn poses_of(take: &Take, fps: u32, frames: u64) -> Result<Vec<Pose>, String> {
    let mut poses: Vec<Pose> = Vec::with_capacity(frames as usize);
    let Take { edits, tape, .. } = take;
    let mut track = Track::new(take.scene.clone(), &take.device, take.rest);
    let recorded = |ms: u64| tape.as_ref().and_then(|(tape, from_ns)| tape.angle(recording_ns(*from_ns, ms)));
    let mut next = 0;
    for i in 0..frames {
        let ms = record::frame_ms(i, fps);
        while next < edits.len() && edits[next].0 <= ms {
            let (at, e) = &edits[next];
            track.apply(e, *at as f64 / 1000.0, recorded(*at)).map_err(|m| format!("at {at} ms: {m}"))?;
            next += 1;
        }
        poses.push(track.pose(ms as f64 / 1000.0, recorded(ms)));
    }
    Ok(poses)
}

/// `ms` of a take on the clock of the recording it shows from `from_ns` on.
fn recording_ns(from_ns: u64, ms: u64) -> u64 {
    from_ns.saturating_add(ms * 1_000_000)
}

/// `frame` whole and in its own shape on a glass as wide to high as `glass`, black around it: the glass is
/// the take's first frame's, and a device that turned or was folded since has another shape (#6295).
fn on_glass(frame: Frame, glass: (u32, u32)) -> Frame {
    let (w, h) = (u64::from(frame.width), u64::from(frame.height));
    let (glass_w, glass_h) = (u64::from(glass.0.max(1)), u64::from(glass.1.max(1)));
    let (wide, high) = (w.max(h * glass_w / glass_h), h.max(w * glass_h / glass_w));
    // Within the encoder's rounding to even sides it is the same shape.
    if (wide - w <= 2 && high - h <= 2) || w == 0 || h == 0 {
        return frame;
    }
    let (wide, high, w, h) = (wide as usize, high as usize, w as usize, h as usize);
    let mut rgba = [0, 0, 0, 255].repeat(wide * high);
    let (left, top) = ((wide - w) / 2, (high - h) / 2);
    for (row, from) in rgba.chunks_exact_mut(wide * 4).skip(top).zip(frame.rgba.chunks_exact(w * 4)) {
        row[left * 4..(left + w) * 4].copy_from_slice(from);
    }
    Frame { width: wide as u32, height: high as u32, rgba }
}

/// One frame drawn, its PNG when the take writes them and its coded ProRes frame when it is a .mov.
type Drawn = Result<(Frame, Option<Vec<u8>>, Option<Vec<u8>>), String>;

/// A 16-bit picture's PNG when the take writes them and its coded ProRes frame when it is a .mov,
/// made on the thread that drew it. The 8-bit picture the H.264 encoder takes is empty for ProRes.
fn from_master(master: &Frame16, png: bool, depth: u32, prores: Option<prores::Quality>, size: (u32, u32)) -> Drawn {
    let png = match (png, depth) {
        (false, _) => None,
        (true, 16) => Some(sim_core::frame::encode_png16(master)?),
        (true, _) => Some(sim_core::frame::encode_png(&master.to_8bit())?),
    };
    let coded = match prores {
        Some(q) => Some(prores::encode_frame(&master.rgba, size, q).map_err(|e| e.to_string())?),
        None => None,
    };
    let picture = if prores.is_some() { Frame { width: 0, height: 0, rgba: Vec::new() } } else { master.to_8bit() };
    Ok((picture, png, coded))
}

/// What a take wrote.
struct Done {
    rendered: u64,
    bytes: u64,
}

#[allow(clippy::too_many_arguments)]
fn render(
    s: &mut Session,
    mut take: Take,
    pick: Pick,
    out: &Output,
    id: u64,
    frames: u64,
    warnings: &mut Vec<String>,
) -> Result<Done, String> {
    if let Some(dir) = &out.frames_dir {
        std::fs::create_dir_all(dir).map_err(|e| format!("`output.frames_dir` {dir}: {e}"))?;
    }
    let poses = std::mem::take(&mut take.poses);
    let mut gpu: Option<Box<dyn GpuTake>> = match pick {
        Pick::Software => None,
        Pick::Gpu => {
            let renderer = scene_renderer::current().ok_or("the GPU renderer went away before the take started")?;
            let on = json!({"device": take.device, "platform": take.platform});
            let environment = crate::methods::dispatch(s, "environment", &on).unwrap_or(Value::Null);
            let spec = TakeSpec { ask: take.ask.clone(), device: take.device.clone(), environment };
            Some(renderer.open(&spec).map_err(|e| format!("the GPU renderer couldn't open the take: {e}"))?)
        }
    };
    let mut changed = 0;
    let mut encoder = match &out.path {
        Some(path) if out.codec == Codec::H264 => Some((
            RgbaEncoder::with_rate(out.size, out.fps, out.fps * KEYFRAME_SECS, out.rate).map_err(|e| e.to_string())?,
            Mp4Sink::create(Path::new(path), out.size)?,
        )),
        _ => None,
    };
    let mut mov = match (&out.path, out.codec.prores()) {
        (Some(path), Some((_, profile))) => Some(MovSink::create(Path::new(path), out.size, out.fps, profile)?),
        _ => None,
    };
    let mut dropped = 0u64;
    let threads = if gpu.is_some() { 1 } else { render_threads() };
    let mut rendered = 0u64;
    let ended = || crate::progress::call_canceled() || !run_lock().as_ref().is_some_and(|r| r.id == id && !r.stop);
    'take: for batch in poses.chunks(threads).enumerate().map(|(n, c)| (n * threads, c)) {
        let (first, chunk) = batch;
        if ended() {
            break;
        }
        let mut screens: Vec<Shown> = Vec::with_capacity(chunk.len());
        for (k, pose) in chunk.iter().enumerate() {
            let Some((tape, from_ns)) = &mut take.tape else {
                screens.push(Shown::one(take.still.clone()));
                continue;
            };
            let t = recording_ns(*from_ns, record::frame_ms((first + k) as u64, out.fps));
            screens.push(match tape.fold_at(t, pose.hinge, &ended) {
                Some(Ok(fold)) => fold,
                // Ended while it looked for a picture: the frames drawn so far stay, as between batches.
                Some(Err(e)) if e == crate::scene_fold::CANCELED => break 'take,
                Some(Err(e)) => return Err(e),
                None => {
                    let frame = tape.frame(s, t)?;
                    Shown::one(Some(Arc::new(match take.ask.shown {
                        Some(glass) => on_glass(frame, glass),
                        None => frame,
                    })))
                }
            });
        }
        let ask = &take.ask;
        let png = out.frames_dir.is_some();
        let prores = out.codec.prores().filter(|_| out.path.is_some()).map(|(q, _)| q);
        let deep = out.png_depth == 16 || prores.is_some();
        let drawn: Vec<Drawn> = if let Some(g) = &mut gpu {
            // One frame at a time, in order: a step's change is drawn from its frame on.
            let mut drawn = Vec::with_capacity(chunk.len());
            for (k, (pose, screen)) in chunk.iter().zip(&screens).enumerate() {
                let index = (first + k) as u64;
                let ms = record::frame_ms(index, out.fps);
                while changed < take.changes.len() && take.changes[changed].0 <= ms {
                    let (_, method, params) = &take.changes[changed];
                    g.change(method, params).map_err(|e| format!("at {ms} ms: `{method}`: {e}"))?;
                    changed += 1;
                }
                let drawn_one = g.frame(pose, ms as f64 / 1000.0, screen).map_err(|e: RenderError| e.to_string()).and_then(|master| {
                    if (master.width, master.height) != out.size {
                        return Err(format!(
                            "the GPU renderer drew {}x{}, not the take's {}x{}",
                            master.width, master.height, out.size.0, out.size.1
                        ));
                    }
                    from_master(&master, png, out.png_depth, prores, out.size)
                });
                let failed = drawn_one.is_err();
                drawn.push(drawn_one);
                if failed {
                    break;
                }
            }
            drawn
        } else {
            std::thread::scope(|scope| {
                let jobs: Vec<_> = chunk
                    .iter()
                    .zip(&screens)
                    .map(|(pose, screen)| {
                        scope.spawn(move || {
                            let mut a = ask.clone();
                            a.hinge = pose.hinge;
                            let solved = screen.solve(&a, pose.camera, pose.turn)?;
                            if deep {
                                let master = screen.render_deep(&a, &solved, out.supersample);
                                return from_master(&master, png, out.png_depth, prores, out.size);
                            }
                            let picture = screen.render(&a, &solved, false, out.supersample);
                            let png = if png { Some(sim_core::frame::encode_png(&picture)?) } else { None };
                            Ok((picture, png, None))
                        })
                    })
                    .collect();
                jobs.into_iter().map(|j| j.join().unwrap_or_else(|_| Err("a frame's drawing panicked".into()))).collect()
            })
        };
        for (k, frame) in drawn.into_iter().enumerate() {
            let index = (first + k) as u64;
            let (picture, png, coded) = frame.map_err(|e| format!("frame {index}: {e}"))?;
            if let (Some(dir), Some(png)) = (&out.frames_dir, png) {
                let file = std::path::Path::new(dir).join(format!("frame-{:06}.png", index + 1));
                std::fs::write(&file, png).map_err(|e| sim_core::screenshot::write_error(&file, &e))?;
            }
            if let Some((enc, sink)) = &mut encoder {
                let pts_ns = index * 1_000_000_000 / u64::from(out.fps);
                let keyframe = index.is_multiple_of(u64::from(out.fps * KEYFRAME_SECS));
                let units = enc
                    .encode(&picture.rgba, out.size, Duration::from_nanos(pts_ns), keyframe)
                    .map_err(|e| format!("frame {index}: {e}"))?;
                dropped += u64::from(units.is_empty());
                for unit in units {
                    sink.push(unit, || enc.parameter_sets())?;
                }
            }
            if let (Some(sink), Some(coded)) = (&mut mov, coded) {
                sink.push(&coded).map_err(|e| format!("frame {index}: {e}"))?;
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
        && let Some((enc, sink)) = encoder
    {
        bytes = sink.finish(|| enc.parameter_sets())?;
    }
    if rendered == frames
        && let Some(sink) = mov
    {
        bytes = sink.finish()?;
    }
    warnings.extend(take.tape.as_ref().and_then(|(tape, _)| tape.fold.as_ref()?.warning()));
    // A stopped take's sink is dropped here: its partial file goes with it.
    if dropped > 0 {
        warnings.push(format!("the encoder dropped {dropped} of {frames} frames"));
    }
    Ok(Done { rendered, bytes })
}

/// `frames_dir`, or the directory it would be made in, is a directory (`create_dir_all` makes
/// what is missing): checked before a frame is drawn, as `shot_path_ready` checks `path`.
fn dir_ready(dir: &str) -> Result<(), String> {
    use std::io::{Error, ErrorKind};
    let fail = |at: &Path, e: &Error| Err(format!("`output.frames_dir`: {}", sim_core::screenshot::write_error(at, e)));
    let mut at = Path::new(dir);
    loop {
        match std::fs::metadata(at) {
            Ok(m) if m.is_dir() => return Ok(()),
            Ok(_) => return fail(at, &Error::from(ErrorKind::NotADirectory)),
            Err(e) if e.kind() != ErrorKind::NotFound => return fail(at, &e),
            Err(_) => match at.parent().filter(|p| !p.as_os_str().is_empty()) {
                Some(up) => at = up,
                None => return Ok(()),
            },
        }
    }
}

/// One encoded frame waiting for its fragment: Annex B bytes, presentation time, keyframe.
type Pending = (Vec<u8>, u64, bool);

/// A fragmented MP4 written as it is encoded: the init segment once the encoder has parameter
/// sets, then a fragment per keyframe's run, each written when the next keyframe starts the next
/// run. So a take holds one run (at most `KEYFRAME_SECS` of frames), never the whole stream. The
/// file is `<path>.part` until [`Mp4Sink::finish`] moves it to `path`; a sink dropped unfinished
/// (a stopped or failed take) removes it, leaving whatever was at `path` as it was.
struct Mp4Sink {
    path: PathBuf,
    part: PathBuf,
    file: Option<std::fs::File>,
    mux: Fmp4Muxer,
    started: bool,
    run: Vec<Pending>,
    seq: u32,
    bytes: u64,
    /// The most frames the sink held at once.
    peak: usize,
}

impl Mp4Sink {
    fn create(path: &Path, (w, h): (u32, u32)) -> Result<Mp4Sink, String> {
        let mut part = path.as_os_str().to_owned();
        part.push(".part");
        let part = PathBuf::from(part);
        let file = std::fs::File::create(&part).map_err(|e| sim_core::screenshot::write_error(&part, &e))?;
        let side = |v: u32| u16::try_from(v).map_err(|e| e.to_string());
        Ok(Mp4Sink {
            path: path.to_owned(),
            part,
            file: Some(file),
            mux: Fmp4Muxer::new(side(w)?, side(h)?, TIMESCALE),
            started: false,
            run: Vec::new(),
            seq: 1,
            bytes: 0,
            peak: 0,
        })
    }

    /// Takes one encoded frame; a keyframe first writes the run before it.
    fn push(&mut self, unit: AccessUnit, sets: impl FnOnce() -> Option<(Vec<u8>, Vec<u8>)>) -> Result<(), String> {
        if unit.keyframe && !self.run.is_empty() {
            self.flush(sets)?;
        }
        self.run.push((unit.data, unit.pts.as_nanos() as u64, unit.keyframe));
        self.peak = self.peak.max(self.run.len());
        Ok(())
    }

    fn write(&mut self, data: &[u8]) -> Result<(), String> {
        let file = self.file.as_mut().ok_or("the take's file is closed")?;
        file.write_all(data).map_err(|e| sim_core::screenshot::write_error(&self.part, &e))?;
        self.bytes += data.len() as u64;
        Ok(())
    }

    /// Writes the run held as one fragment (and the init segment before the first).
    fn flush(&mut self, sets: impl FnOnce() -> Option<(Vec<u8>, Vec<u8>)>) -> Result<(), String> {
        if self.run.is_empty() {
            return Ok(());
        }
        if !self.started {
            let (sps, pps) = sets().ok_or("the encoder produced no parameter sets")?;
            let init = self.mux.init(&sps, &pps).map_err(|e| e.to_string())?;
            self.write(&init)?;
            self.started = true;
        }
        let seq = self.seq;
        let run: Vec<Sample<'_>> = self.run.iter().map(|(d, pts, key)| Sample { annexb: d, pts_ns: *pts, keyframe: *key }).collect();
        let media = self.mux.segment(&run, seq).map_err(|e| format!("fragment {seq}: {e}"))?.media;
        // A file's fragments need no segment type box: a player reads `moof`s straight after `moov`.
        let skip = if media.len() >= 8 && &media[4..8] == b"styp" {
            u32::from_be_bytes([media[0], media[1], media[2], media[3]]) as usize
        } else {
            0
        };
        self.write(&media[skip.min(media.len())..])?;
        self.run.clear();
        self.seq += 1;
        Ok(())
    }

    /// Writes the last run and moves the file to `path`: its size in bytes.
    fn finish(mut self, sets: impl FnOnce() -> Option<(Vec<u8>, Vec<u8>)>) -> Result<u64, String> {
        self.flush(sets)?;
        if let Some(file) = self.file.take() {
            file.sync_all().map_err(|e| sim_core::screenshot::write_error(&self.part, &e))?;
        }
        std::fs::rename(&self.part, &self.path).map_err(|e| sim_core::screenshot::write_error(&self.path, &e))?;
        self.part = PathBuf::new();
        Ok(self.bytes)
    }
}

impl Drop for Mp4Sink {
    fn drop(&mut self) {
        drop(self.file.take());
        if !self.part.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.part);
        }
    }
}

/// A ProRes `.mov` written as it is coded: the frames go to `<path>.part` and the index after
/// them, and [`MovSink::finish`] moves the file to `path`. Dropped unfinished (a stopped or failed
/// take) it removes the partial file.
struct MovSink {
    path: PathBuf,
    part: PathBuf,
    mov: Option<MovWriter<std::io::BufWriter<std::fs::File>>>,
}

impl MovSink {
    fn create(path: &Path, size: (u32, u32), fps: u32, profile: sim_encode::mov::Profile) -> Result<MovSink, String> {
        let mut part = path.as_os_str().to_owned();
        part.push(".part");
        let part = PathBuf::from(part);
        let file = std::fs::File::create(&part).map_err(|e| sim_core::screenshot::write_error(&part, &e))?;
        // A sink that fails to start has made the file: it removes it as it drops.
        let mut sink = MovSink { path: path.to_owned(), part, mov: None };
        let writer = std::io::BufWriter::with_capacity(1 << 20, file);
        sink.mov = Some(MovWriter::new(writer, size, (fps, 1), profile).map_err(|e| e.to_string())?);
        Ok(sink)
    }

    fn push(&mut self, frame: &[u8]) -> Result<(), String> {
        let mov = self.mov.as_mut().ok_or("the take's file is closed")?;
        mov.push(frame).map_err(|e| format!("{}: {e}", self.part.display()))
    }

    /// Writes the index and moves the file to `path`: its size in bytes.
    fn finish(mut self) -> Result<u64, String> {
        let mov = self.mov.take().ok_or("the take's file is closed")?;
        let (writer, bytes) = mov.finish().map_err(|e| format!("{}: {e}", self.part.display()))?;
        let file = writer.into_inner().map_err(|e| sim_core::screenshot::write_error(&self.part, e.error()))?;
        file.sync_all().map_err(|e| sim_core::screenshot::write_error(&self.part, &e))?;
        drop(file);
        std::fs::rename(&self.part, &self.path).map_err(|e| sim_core::screenshot::write_error(&self.path, &e))?;
        self.part = PathBuf::new();
        Ok(bytes)
    }
}

impl Drop for MovSink {
    fn drop(&mut self) {
        drop(self.mov.take());
        if !self.part.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.part);
        }
    }
}

// The tests drive sessions built by `methods::tests`, which need Unix sockets.
#[cfg(all(test, unix))]
mod tests;
