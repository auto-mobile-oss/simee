//! `fold` on iOS: the iPhone Duo's hinge ([`sim_core::duo`]). An in-device program
//! (`native/displaytool.m`, built on first use and cached) asks SpringBoard to sweep its synthetic
//! hinge to the angle asked for, or to replay its hand recording of the real device; SpringBoard
//! moves the content to the other screen when the hinge crosses its swap boundary, and the answer
//! says which screen shows it then and the angle SpringBoard logged last.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};
use sim_core::duo::{self, Screen};
use sim_core::hid::Orientation;
use sim_coresim::{Device, ExecOutput};

use crate::params::{err, opt_bool, opt_orientation, str_param};

/// The in-device display tool's source.
const SOURCE: &str = include_str!("../native/displaytool.m");
/// The entitlement SpringBoard's display tool service asks its clients for, linked into the tool.
const ENTITLEMENTS: &str = include_str!("../native/displaytool.entitlements");
/// How long the content may take to land on the other screen after SpringBoard's reply.
const SETTLE: Duration = Duration::from_secs(3);
/// How long to wait for SpringBoard's pose log to start before moving the hinge anyway.
const LOG_READY: Duration = Duration::from_secs(1);
/// How long after SpringBoard's reply its lines may still say where the fold ended: a tent's
/// transition is canceled 1.3 s after the hinge stalls (iOS 27.2), so 3 s leaves room on a
/// loaded host. Lines that say it sooner end the wait sooner.
const POSE_WAIT: Duration = Duration::from_secs(3);
/// How long, at most, after SpringBoard logs a pose a fold keeps it: [`POSE_WAIT`], [`SETTLE`] and
/// some seconds for a loaded host.
const KEPT_AFTER_POSE_S: u64 = 10;
/// How long a request whose lines show only its sweep's start (`absoluteSweeping`) may stay quiet
/// before simee takes it as a sweep that moved no content: SpringBoard answers once the sweep is
/// over, and a transition starts during the sweep, so its `STARTING` is already logged then; this
/// leaves room for the log stream's own delay.
const SWEEP_QUIET: Duration = Duration::from_millis(500);

/// The display tool built for a device's runtime, and what its kept settings are keyed by.
struct Tool {
    path: PathBuf,
    runtime: String,
    /// The runtime's build (`ProductBuildVersion`), empty when its root doesn't say.
    build: String,
}

impl Tool {
    fn key<'a>(&'a self, flags: &'a [String]) -> duo::KeptKey<'a> {
        let tool = self.path.file_name().and_then(|n| n.to_str()).unwrap_or("displaytool");
        duo::KeptKey { tool, runtime: &self.runtime, build: &self.build, flags }
    }
}

pub fn built_display_tool(sdk: sim_netshape::Sdk) -> Result<PathBuf, String> {
    sim_netshape::entitled_tool(sdk, "displaytool", SOURCE, ENTITLEMENTS, &["-framework", "Foundation"])
}

pub fn built_hinge_relay(sdk: sim_netshape::Sdk) -> Result<PathBuf, String> {
    let (source, entitlements) = (sim_coresim::RELAY_SOURCE, sim_coresim::RELAY_ENTITLEMENTS);
    sim_netshape::entitled_tool(sdk, "hingerelay", source, entitlements, &["-framework", "Foundation"])
}

/// The display tool for the device's simulator SDK, built on first use.
fn tool(device: &Device) -> Result<Tool, String> {
    let runtime = device.info().runtime_id;
    let sdk = sim_netshape::Sdk::for_runtime(&runtime)?;
    let path = built_display_tool(sdk)?;
    let build = device
        .runtime_root()
        .ok()
        .and_then(|root| std::fs::read_to_string(Path::new(&root).join("System/Library/CoreServices/SystemVersion.plist")).ok())
        .and_then(|plist| duo::runtime_build(&plist))
        .unwrap_or_default();
    Ok(Tool { path, runtime, build })
}

/// `fold`'s options for an iPhone Duo, from its parameters: where the hinge goes (`folded`, an
/// `angle` or a `posture`, with an optional `orientation` over the posture's), and how: `motion`
/// (sweep or hand), `duration` (a sweep's; none is SpringBoard's median hand fold), `profile`
/// (continuous by default) and `band` (a hand replay's speed).
pub fn request(p: &Value) -> Result<duo::Fold, String> {
    request_told(p, |o| o)
}

/// [`request`] with the `orientation` given as the display tool is told it (`told`).
fn request_told(p: &Value, told: impl FnOnce(Orientation) -> Orientation) -> Result<duo::Fold, String> {
    let mut target = duo::target(opt_bool(p, "folded")?, p.get("angle").and_then(Value::as_f64), str_param(p, "posture"))?;
    if let Some(o) = opt_orientation(p)? {
        target = target.with_orientation(told(o));
    }
    let duration = match p.get("duration") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_f64().ok_or_else(|| format!("`duration` must be a number of seconds, not {v}"))?),
    };
    let band = str_param(p, "band").map(|b| duo::Band::parse(Some(b))).transpose()?;
    duo::Fold::new(target, duration, duo::Profile::parse(str_param(p, "profile"))?, duo::Motion::parse(str_param(p, "motion"))?, band)
}

/// `fold` for an iPhone Duo ([`request`]). Answers with the angle SpringBoard left the hinge at
/// (`angle`, and in `angle_source` what says so; the one asked for, `target`, when nothing does: [`duo::unmoved`]) and its posture (the one asked for, `laptop` or `tent`, when the hinge reached it; `springboard_posture` is SpringBoard's own name for the angle), whether the device
/// shows its outer screen, the screen in use (`display`, and in `display_source` what says so: `settle`) with its size, the space tap, swipe and
/// touch then take, how the hinge moved, and how long the fold took (`seconds`).
pub fn fold(device: &Device, p: &Value) -> Result<Value, String> {
    let fold = request(p)?;
    let folded = opt_bool(p, "folded")?;
    let info = device.info();
    if !duo::folds(&info.device_type_id) {
        return Err(format!("folding needs an iPhone Duo (two built-in screens); {} is {}", info.name, info.label()));
    }
    let (outer, inner) = device.builtin_displays().map_err(err)?;
    let Some(inner) = inner else {
        return Err(format!("{} has no inner screen yet; boot it and try again", info.name));
    };
    // The orientation names what the screen the fold lands on shows, as `rotate`'s does: the
    // tool is told the cover screen's landscapes swapped, and a posture's own is named so.
    let lands = duo::screen_after(duo::active(outer.lit(), inner.lit()), fold.target.angle);
    let given = opt_orientation(p)?;
    let oriented = duo::fold_orientation(lands, given, fold.target.orientation.filter(|_| given.is_none()));
    let fold = request_told(p, |o| duo::sweep_orientation(lands, o))?;
    let tool = tool(device)?;
    let flags = fold.args();
    // Parsed before the hinge moves and the pose log starts: a first parse takes seconds.
    let (settings, kept) = settings(device, &tool, &flags, false)?;
    if let Some(o) = fold.turn_first() {
        // A replay's settings carry no orientation: a sweep to where the hinge is carries it.
        sweep_to(device, &tool, o).map_err(|e| format!("fold: turning the device first: {e}"))?;
    }
    // The hinge is about to move: forget where it rested, so a fold that fails partway leaves no
    // stale angle for the next turn.
    let springboard = springboard(device);
    let kept_at = springboard.as_ref().and_then(kept_pose).map(|(_, at)| at);
    if let Some(sb) = &springboard {
        remember_pose(sb, None);
    }
    let before = duo::active(outer.lit(), inner.lit());
    let poses = PoseLog::start(device);
    let started = Instant::now();
    let sent = send(device, &tool, &flags, settings, kept);
    let swept = started.elapsed();
    let out = match sent {
        Ok(out) => out,
        Err(e) => {
            poses.into_iter().for_each(PoseLog::stop);
            return Err(format!("fold: {e}"));
        }
    };
    // SpringBoard's pose lines for this request say where the hinge stopped and which screen it
    // left in use (the angle alone doesn't between the ends: the swap boundary depends on the way
    // it moved).
    let lines = match poses {
        Some(mut log) => {
            let lines = log.wait(out.pid, Instant::now() + POSE_WAIT, SWEEP_QUIET);
            log.stop();
            lines
        }
        None => Vec::new(),
    };
    let logged = duo::logged_angle(lines.iter().map(String::as_str));
    // At either end the angle says which screen; between, SpringBoard's lines do.
    let expected = duo::expected_screen(fold.target.angle).or_else(|| duo::logged_screen(before, lines.iter().map(String::as_str)));
    let moved_to = duo::moved_to(lines.iter().map(String::as_str));
    let (screen, screen_source) = settle(|| (outer.lit(), inner.lit()), before, expected, moved_to, SETTLE);
    let (angle, source) = match logged {
        Some(angle) => (angle, "springboard"),
        // Nothing logged: the hinge was there already, or its lines were missed.
        None => {
            let resting = springboard.as_ref().and_then(|sb| {
                let up_s = unix_now().saturating_sub(sb.started_s).min(duo::REST_READ_MAX_S);
                // The kept pose's own line is in the time since it was kept (and a little before:
                // KEPT_AFTER_POSE_S), which reads faster than an hour with many folds in it. The kept angle
                // itself confirms nothing: it may be one that was only requested.
                let since = kept_at.map(|at| unix_now().saturating_sub(at)).filter(|&s| s < up_s);
                let recent = since.map(|s| format!("{}s", s + KEPT_AFTER_POSE_S));
                recent.into_iter().chain([duo::log_window(up_s)]).find_map(|window| {
                    let log = springboard_log(device, &window).ok()?;
                    duo::rested(log.lines(), sb.pid)
                })
            });
            let swept = duo::swept(lines.iter().map(String::as_str));
            duo::unmoved(fold.target.angle, swept, resting, duo::lit_rest(outer.lit(), inner.lit()))
        }
    };
    if let Some(sb) = &springboard {
        remember_pose(sb, Some(angle));
    }
    if folded.is_some_and(|f| f != (screen == Screen::Outer)) {
        return Err(format!(
            "SpringBoard moved the hinge but the {} screen still shows the device; it may not serve simee's display tool on {}",
            screen.as_str(),
            info.runtime_id
        ));
    }
    let shown = if screen == Screen::Inner { &inner } else { &outer };
    // Upright, as `screen` reports it and touches take it (#943).
    let raw = shown.size().map_err(err)?;
    let (width, height) = crate::ios::upright_turn(device, shown, raw).turned(raw);
    let hand = fold.motion == duo::Motion::Hand;
    Ok(json!({
        "angle": angle,
        "angle_source": source,
        "target": fold.target.angle,
        "posture": fold.target.posture_at(angle),
        "springboard_posture": duo::posture(angle),
        "folded": screen == Screen::Outer,
        "display": screen.as_str(),
        "display_source": screen_source,
        "width": width,
        "height": height,
        "motion": fold.motion.as_str(),
        "profile": if hand { Value::Null } else { json!(fold.profile.as_str()) },
        "band": if hand { json!(fold.band.as_str()) } else { Value::Null },
        "duration": fold.duration,
        "orientation": oriented.map(|(_, named)| named.as_str()),
        "seconds": (swept.as_secs_f64() * 1000.0).round() / 1000.0,
    }))
}

/// The screen an iPhone Duo shows (the lit one, [`duo::active`]) and the orientation it shows
/// there ([`duo::shown_orientation`]); `None` where its screens or the interface orientation
/// can't be read.
pub fn shown(device: &Device) -> Option<(Screen, Orientation)> {
    let (outer, inner) = device.builtin_displays().ok()?;
    let inner = inner?;
    let screen = duo::active(outer.lit(), inner.lit());
    let display = if screen == Screen::Inner { &inner } else { &outer };
    let ui = display.ui_orientation()?;
    let raw = display.size().ok()?;
    Some((screen, duo::shown_orientation(&device.info().device_type_id, raw, ui)))
}

/// How a `rotate` of an iPhone Duo went ([`turn`]).
#[derive(Debug)]
pub struct Turned {
    /// The path that turned it.
    pub path: duo::TurnPath,
    /// The orientation the lit screen shows after, as read ([`shown`]).
    pub shown: Option<Orientation>,
    /// Why the relay didn't turn it, where `auto` went on to the sweep.
    pub fallback: Option<String>,
    /// That the device turned but the app in front kept its own orientation.
    pub note: Option<String>,
}

/// How long a relay orientation may take to show: it shows in about 0.3 s (iOS 27.2).
const RELAY_SHOWS: Duration = Duration::from_millis(700);
/// How long a sweep's orientation may take to show after SpringBoard's reply.
const SWEEP_SHOWS: Duration = Duration::from_secs(1);

/// Turns an iPhone Duo to `next`, as the lit screen `shown` ([`shown`], read before) names it,
/// by the paths `via` picks ([`duo::turn_plan`]). The relay (`relay` runs its steps on the
/// device's input worker) sends the orientation, and when the screen doesn't show it in time
/// takes SpringBoard's pose back from a sweep first ([`duo::relay_takeover`]). The sweep goes to
/// where the hinge rests and carries the orientation the display tool names for the lit screen
/// ([`duo::sweep_orientation`]): the cover screen swaps its landscapes.
pub fn turn(
    device: &Device,
    next: Orientation,
    via: duo::Via,
    shown_before: Option<(Screen, Orientation)>,
    relay: impl FnMut(Vec<duo::RelayStep>) -> Result<(), String>,
) -> Result<Turned, String> {
    let info = device.info();
    let sb = springboard(device).ok_or("the device has no SpringBoard running; is it booted?")?;
    let since_sweep = kept_pose(&sb).map(|(_, at)| unix_now().saturating_sub(at));
    let refusal = duo::relay_refusal(next, sim_core::hinge_relay::refusal(&info.runtime_id), since_sweep);
    let plan = duo::turn_plan(via, refusal)?;
    let screen = shown_before.map_or(Screen::Outer, |(screen, _)| screen);
    turn_by(&mut OnDevice { device, sb: &sb, relay }, plan, next, screen, shown_before.map(|(_, o)| o))
}

/// What [`turn`] does to the device, apart from the order it does it in, so that order is tested
/// without a device.
trait TurnOps {
    /// Runs relay steps on the device's input worker.
    fn relay(&mut self, steps: Vec<duo::RelayStep>) -> Result<(), String>;
    /// The orientation the lit screen shows once it shows `want`, or what it shows when `within`
    /// has passed ([`shown`]).
    fn landed(&mut self, want: Orientation, within: Duration) -> Option<Orientation>;
    /// Where the hinge rests ([`resting`]).
    fn resting(&mut self) -> Result<f64, String>;
    /// A sweep to where the hinge rests, telling the display tool `told` ([`sweep_to`]).
    fn sweep(&mut self, told: Orientation) -> Result<(), String>;
    /// Whether the relay holds SpringBoard's pose ([`duo::relay_holds`]).
    fn relay_holds(&mut self) -> bool;
    /// Records that the relay holds it now.
    fn mark_relay(&mut self);
}

struct OnDevice<'a, R> {
    device: &'a Device,
    sb: &'a Springboard,
    relay: R,
}

impl<R: FnMut(Vec<duo::RelayStep>) -> Result<(), String>> TurnOps for OnDevice<'_, R> {
    fn relay(&mut self, steps: Vec<duo::RelayStep>) -> Result<(), String> {
        (self.relay)(steps)
    }

    fn landed(&mut self, want: Orientation, within: Duration) -> Option<Orientation> {
        let deadline = Instant::now() + within;
        loop {
            let now = shown(self.device).map(|(_, o)| o);
            if now == Some(want) || Instant::now() >= deadline {
                return now;
            }
            std::thread::sleep(duo::TURN_RECHECK);
        }
    }

    fn resting(&mut self) -> Result<f64, String> {
        resting(self.device, self.sb)
    }

    fn sweep(&mut self, told: Orientation) -> Result<(), String> {
        sweep_to(self.device, &tool(self.device)?, told)
    }

    fn relay_holds(&mut self) -> bool {
        relay_holds(self.sb)
    }

    fn mark_relay(&mut self) {
        mark_relay(self.sb);
    }
}

/// Where simee keeps each iPhone Duo's last refused `rotate` ask ([`duo::last_turn`]).
fn turns_path() -> PathBuf {
    sim_netshape::cache_dir().join("duo-turns")
}

/// The last `rotate` ask the app in front of `device` refused under its running SpringBoard, so
/// a bare rotate walks past it ([`duo::bare_step`]) from one CLI call to the next.
pub fn last_turn(device: &Device) -> Option<duo::LastTurn> {
    let sb = springboard(device)?;
    duo::last_turn(&std::fs::read_to_string(turns_path()).unwrap_or_default(), &sb.key())
}

/// Whether simee keeps a refused ask for `udid` (under any SpringBoard).
pub fn has_turn(udid: &str) -> bool {
    duo::has_turn(&std::fs::read_to_string(turns_path()).unwrap_or_default(), udid)
}

/// Records `turn` as the ask `device`'s running SpringBoard refused, under the same kind of lock
/// as `remember_pose_in`. `None`, or no SpringBoard to key it by, forgets it
/// ([`forget_turn`]).
pub fn remember_turn(device: &Device, turn: Option<duo::LastTurn>) {
    let udid = device.info().udid;
    match (turn, turn.and_then(|_| springboard(device))) {
        (Some(turn), Some(sb)) => update_turns(&udid, Some((&sb.key(), turn))),
        _ => forget_turn(&udid),
    }
}

/// Forgets `udid`'s refused ask: a turn showed, or a fold moved the hinge or swapped the screen.
pub fn forget_turn(udid: &str) {
    update_turns(udid, None);
}

fn update_turns(udid: &str, turn: Option<(&duo::KeptPose<'_>, duo::LastTurn)>) {
    let path = turns_path();
    let _guard =
        std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(path.with_extension("lock")).ok().and_then(|f| {
            f.lock().ok()?;
            Some(f)
        });
    let was = std::fs::read_to_string(&path).unwrap_or_default();
    keep(&path, &was, &duo::turns_with(&was, udid, turn));
}

/// Where simee records when the hinge relay last held each SpringBoard's pose: [`poses_path`]'s
/// lines, the angle unused.
fn relay_marks_path() -> PathBuf {
    sim_netshape::cache_dir().join("duo-relay")
}

/// [`duo::relay_holds`] for the SpringBoard `sb`, from simee's records.
fn relay_holds(sb: &Springboard) -> bool {
    let marks = std::fs::read_to_string(relay_marks_path()).unwrap_or_default();
    duo::relay_holds(kept_pose(sb).map(|(_, at)| at), duo::kept_pose_at(&marks, &sb.key()).map(|(_, at)| at))
}

/// Records that the relay holds `sb`'s pose: it turned the device or moved its hinge.
fn mark_relay(sb: &Springboard) {
    remember_pose_in(&relay_marks_path(), &sb.key(), Some(0.0));
}

/// [`turn`]'s paths in order (`plan`, [`duo::turn_plan`]) until one turns the device to `next`,
/// on the lit `screen` that showed `shown` before; each one that fails is the next one's
/// `fallback_reason`.
fn turn_by(
    ops: &mut impl TurnOps,
    (paths, mut fallback): (Vec<duo::TurnPath>, Option<String>),
    next: Orientation,
    screen: Screen,
    shown: Option<Orientation>,
) -> Result<Turned, String> {
    let mut last_err = None;
    for path in paths {
        let done = match path {
            duo::TurnPath::Relay => relay_turn(ops, next, shown),
            duo::TurnPath::Sweep => ops.sweep(duo::sweep_orientation(screen, next)).map_err(|e| format!("rotate: {e}")).map(|()| {
                let now = ops.landed(next, SWEEP_SHOWS);
                (now, now.filter(|o| *o != next).map(|kept| refused(next, kept)))
            }),
        };
        match done {
            Ok((shown, note)) => return Ok(Turned { path, shown, fallback, note }),
            Err(e) => {
                fallback = Some(e.clone());
                last_err = Some(e);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| "rotate: no path could turn the device".into()))
}

/// The relay path of [`turn`]: the orientation alone (it moves no hinge), then, when the screen
/// doesn't show it in [`RELAY_SHOWS`], either the app in front refused it (the relay holds
/// SpringBoard's pose, [`duo::relay_holds`]: the device turned, said in a note) or a sweep holds
/// the pose and the takeover takes it back, which needs the hinge resting at an end
/// ([`duo::relay_nudge`]). A takeover that fails partway puts the relay's hinge back at its end
/// ([`duo::relay_end`]) where it can. An error, so `auto` goes on to the sweep, where the relay
/// can't run or the screen can't be read.
fn relay_turn(ops: &mut impl TurnOps, next: Orientation, shown: Option<Orientation>) -> Result<RelayTurned, String> {
    ops.relay(vec![duo::RelayStep::Orient(next)]).map_err(|e| format!("the hinge relay: {e}"))?;
    let now = ops.landed(next, RELAY_SHOWS);
    if now == Some(next) {
        ops.mark_relay();
        return Ok((now, None));
    }
    if let (Some(kept), true) = (now, ops.relay_holds()) {
        return Ok((now, Some(refused(next, kept))));
    }
    let rest = ops.resting()?;
    let steps = duo::relay_takeover(now.or(shown).unwrap_or(next), rest, next);
    if steps.is_empty() {
        return Err(format!("the hinge rests at {rest}°, between closed and open flat, where moving the relay's hinge can fold"));
    }
    if let Err(e) = ops.relay(steps) {
        let end = duo::relay_end(rest);
        return Err(match ops.relay(vec![duo::RelayStep::Angle(end)]) {
            Ok(()) => format!("the hinge relay: {e}"),
            Err(back) => format!("the hinge relay: {e}; putting its hinge back at {end}° failed too: {back}"),
        });
    }
    // The relay's hinge moved: SpringBoard follows the relay again.
    ops.mark_relay();
    match ops.landed(next, RELAY_SHOWS) {
        now if now == Some(next) => Ok((now, None)),
        Some(kept) => Ok((Some(kept), Some(refused(next, kept)))),
        None => Err("the hinge relay's orientation can't be read on the screen".into()),
    }
}

/// What the relay path answers: the orientation the screen shows, and a note where the app in
/// front didn't follow the turn.
type RelayTurned = (Option<Orientation>, Option<String>);

/// The note for an app that keeps `kept` when the device turns to `next`.
fn refused(next: Orientation, kept: Orientation) -> String {
    format!("the device turned to {}; the app in front stays in {} (it doesn't turn that way)", next.as_str(), kept.as_str())
}

/// The display tool's options, which `fold {continuous: true}` doesn't take: the relay moves the
/// hinge to an angle the way Xcode's hinge slider does, with its own 0.3 s interpolation.
const NOT_CONTINUOUS: &[&str] = &["folded", "posture", "motion", "duration", "profile", "band", "orientation"];

/// The angle of `fold {angle, continuous: true}`: a number of degrees, with none of the display
/// tool's options.
pub fn continuous_angle(p: &Value) -> Result<f64, String> {
    if let Some(name) = NOT_CONTINUOUS.iter().find(|n| p.get(**n).is_some_and(|v| !v.is_null())) {
        return Err(format!("`{name}` is the display tool's: `continuous` takes `angle` alone (0-180)"));
    }
    match p.get("angle") {
        Some(v) => v.as_f64().filter(|a| a.is_finite()).ok_or_else(|| format!("`angle` must be a number of degrees, not {v}")),
        None => Err("`continuous` needs `angle` (0-180)".into()),
    }
}

/// The hinge relay program for the device's simulator SDK, built on first use and cached by its
/// source (entitlements included), as the display tool is; then started on `device` (an iPhone
/// Duo of a verified runtime: checked before anything is built).
pub fn relay(device: &Device) -> Result<sim_coresim::HingeRelay, String> {
    let info = device.info();
    if !duo::folds(&info.device_type_id) {
        return Err(format!("folding needs an iPhone Duo (two built-in screens); {} is {}", info.name, info.label()));
    }
    if let Some(why) = sim_core::hinge_relay::refusal(&info.runtime_id) {
        return Err(format!("unavailable: {why}"));
    }
    let path = built_hinge_relay(sim_netshape::Sdk::for_runtime(&info.runtime_id)?)?;
    sim_coresim::HingeRelay::start(device, &path).map_err(err)
}

/// `fold {continuous: true}`'s answer: the whole degrees sent (`angle`), the angle asked for
/// (`target`) and the posture `angle` names.
/// With `held_s` while a sweep before it still holds the pose, so the angle has no effect.
pub fn continuous_answer(target: f64, degrees: u32, held_s: Option<u64>) -> Value {
    let mut out = json!({"angle": degrees, "target": target, "posture": duo::posture(f64::from(degrees)), "continuous": true});
    if let Some(s) = held_s {
        out["held_s"] = json!(s);
    }
    out
}

/// How long the last `fold` by the display tool still holds the pose of `udid` against the relay.
pub fn held_s(udid: &str) -> Option<u64> {
    duo::held_s(&std::fs::read_to_string(poses_path()).unwrap_or_default(), udid, unix_now())
}

/// The running SpringBoard of a device: its pid and start time, what a kept pose is for.
struct Springboard {
    udid: String,
    pid: i32,
    started_s: u64,
}

impl Springboard {
    fn key(&self) -> duo::KeptPose<'_> {
        duo::KeptPose { udid: &self.udid, springboard: self.pid, started_s: self.started_s }
    }
}

/// The device's running SpringBoard, from its process tree (libproc).
fn springboard(device: &Device) -> Option<Springboard> {
    let udid = device.info().udid;
    let root = sim_coresim::procs::launchd_sim(&udid)?;
    let pid =
        sim_coresim::procs::tree(root).into_iter().find(|&pid| sim_coresim::procs::proc(pid).is_some_and(|p| p.name() == "SpringBoard"))?;
    let started_s = sim_coresim::procs::task(pid)?.start_s;
    Some(Springboard { udid, pid, started_s })
}

/// Where the device's hinge rests as simee last left it, kept beside the display tool
/// ([`duo::kept_pose`]); every fold and turn of any simee process updates it.
fn poses_path() -> PathBuf {
    sim_netshape::cache_dir().join(duo::POSES_FILE)
}

/// The kept angle and the Unix second it was written.
fn kept_pose(sb: &Springboard) -> Option<(f64, u64)> {
    duo::kept_pose_at(&std::fs::read_to_string(poses_path()).unwrap_or_default(), &sb.key())
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Records where the hinge rests (`None`: forgets it, a fold is about to move it).
fn remember_pose(sb: &Springboard, angle: Option<f64>) {
    remember_pose_in(&poses_path(), &sb.key(), angle);
}

/// The read-modify-write of [`remember_pose`], under an advisory lock on a sibling `.lock` file, so
/// two simee processes (a farm runs one per device) can't each write a file built from what they
/// read before the other's write and lose its line, or bring back an angle it forgot. When the
/// lock can't be taken (a read-only cache), it runs unlocked: the file is only a cache.
fn remember_pose_in(path: &Path, key: &duo::KeptPose<'_>, angle: Option<f64>) {
    let _guard =
        std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(path.with_extension("lock")).ok().and_then(|f| {
            f.lock().ok()?;
            Some(f)
        });
    let was = std::fs::read_to_string(path).unwrap_or_default();
    keep(path, &was, &duo::poses_with(&was, key, angle, unix_now()));
}

/// Sends SpringBoard `orientation` with a sweep to where the hinge rests ([`rest`]): the display
/// tool can't send an orientation without a position (a swap with none goes to the other screen),
/// so the position is the hinge's own.
fn sweep_to(device: &Device, tool: &Tool, orientation: Orientation) -> Result<(), String> {
    let sb = springboard(device).ok_or("the device has no SpringBoard running; is it booted?")?;
    let angle = resting(device, &sb)?;
    let fold = duo::Fold::turn(angle, orientation);
    let flags = fold.args();
    let (settings, kept) = settings(device, tool, &flags, false)?;
    send(device, tool, &flags, settings, kept)?;
    remember_pose(&sb, Some(angle));
    Ok(())
}

/// Where the hinge of the device `sb` runs on rests ([`rest`]).
fn resting(device: &Device, sb: &Springboard) -> Result<f64, String> {
    let lit = || {
        let (outer, inner) = device.builtin_displays().ok()?;
        duo::lit_rest(outer.lit(), inner?.lit())
    };
    let up_s = unix_now().saturating_sub(sb.started_s);
    rest(kept_pose(sb), unix_now(), up_s, |secs| springboard_log(device, &duo::log_window(secs)), sb.pid, lit)
}

/// Where the hinge rests, the cheapest answer first, `kept` as `(angle, written at)`:
/// 1. where simee last left it under this SpringBoard, unless the lit screen contradicts it
///    (another tool folded the device since: the entry is dropped) or SpringBoard logged a pose
///    since it was written (another tool moved the hinge without crossing a swap boundary: the
///    newer line wins). `show` reads the time since it was written, at most the past hour; a pose
///    kept longer ago than that, with no line in the hour, has the rest of that time read once,
///    like step 3 (the turn then keeps it again, so the next read is short);
/// 2. else the last pose in the past hour of the running SpringBoard's (`springboard`) log
///    (`show`, about a second; iOS 27.2 logs `fullyClosed` as SpringBoard starts);
/// 3. else, for a SpringBoard up longer than that hour (`up_s`), its whole life once: slow on a
///    long-running device (about six seconds a day of uptime). It finds the start-up pose unless
///    the log no longer holds it (a device up long enough for retention to drop it);
/// 4. else the lit screen (`lit`), only once the read covered the whole life: nothing has swept
///    the hinge off either end. Over a partial read it says nothing (a book at 100° lights the
///    inner screen, a tent the outer one).
///
/// With none of them the turn is refused rather than guessed (a guess moves the hinge). `show`
/// takes how many seconds back to read; `now_s` is the Unix time.
fn rest(
    kept: Option<(f64, u64)>,
    now_s: u64,
    up_s: u64,
    mut show: impl FnMut(u64) -> Result<String, String>,
    springboard: i32,
    lit: impl FnOnce() -> Option<f64>,
) -> Result<f64, String> {
    let lit = lit();
    if let Some((angle, at)) = kept.filter(|&(a, _)| !duo::contradicts_lit(a, lit)) {
        let since = now_s.saturating_sub(at);
        let mut newer = |secs| show(secs).ok().and_then(|log| duo::resting_angle(log.lines(), springboard));
        let hour = newer(since.min(duo::REST_READ_MAX_S));
        let older = || if since > duo::REST_READ_MAX_S { newer(since) } else { None };
        return Ok(hour.or_else(older).unwrap_or(angle));
    }
    if let Some(angle) = duo::resting_angle(show(up_s.min(duo::REST_READ_MAX_S))?.lines(), springboard) {
        return Ok(angle);
    }
    let whole_life = up_s <= duo::REST_READ_MAX_S;
    if !whole_life && let Some(angle) = duo::resting_angle(show(up_s)?.lines(), springboard) {
        return Ok(angle);
    }
    lit.ok_or_else(|| {
        "SpringBoard hasn't logged where the hinge rests and neither screen alone is lit, and turning a Duo sweeps to where it rests; \
         try again once the device settles, or fold it to a posture first (`simee fold <device> half-opened`)"
            .to_owned()
    })
}

/// SpringBoard's pose lines over the last `window` of the device's log (`log show`, in the device).
fn springboard_log(device: &Device, window: &str) -> Result<String, String> {
    let args = ["show", "--last", window, "--style", "compact", "--predicate", duo::POSE_LOG_PREDICATE].map(str::to_owned);
    device.exec("log", &args, &[]).map(|out| out.stdout).map_err(err)
}

/// Sends the display tool's verb (`flags[0]`) with the settings `hex`. Settings that came from the kept file
/// (`kept`) and that the tool or SpringBoard rejected as settings ([`stale_settings`]) are dropped
/// and parsed again, once: a kept line that a runtime no longer takes heals instead of failing
/// every later fold. A timeout or a refusal is SpringBoard's answer to a good request: sending it
/// again would move the hinge a second time.
fn send(device: &Device, tool: &Tool, flags: &[String], hex: String, kept: bool) -> Result<ExecOutput, String> {
    let run = |hex: String| device.exec(&tool.path.display().to_string(), &[flags[0].clone(), hex], &[]).map_err(err);
    let out = run(hex)?;
    match duo::tool_finished(&out.stdout, &out.stderr) {
        Ok(()) => Ok(out),
        Err(said) if kept && stale_settings(&said) => {
            let (fresh, _) = settings(device, tool, flags, true)?;
            let out = run(fresh)?;
            duo::tool_finished(&out.stdout, &out.stderr).map(|()| out)
        }
        Err(said) => Err(said),
    }
}

/// SpringBoard's settings for the display tool's `flags` ([`duo::kept_settings`]): kept beside the
/// tool once its `parse` has run SpringBoard's own parser, which takes seconds to load; `fresh`
/// parses again and replaces the kept line. Answers whether they came from the file. It holds the [`duo::KEPT_ENTRIES`] most
/// recently used. It is rewritten whole (a temporary file renamed over it), so two folds at once
/// each leave a whole file; one's entry may be lost, and that fold's flags parse again next time.
fn settings(device: &Device, tool: &Tool, flags: &[String], fresh: bool) -> Result<(String, bool), String> {
    let key = tool.key(flags);
    let kept_path = tool.path.with_extension("settings");
    let kept = std::fs::read_to_string(&kept_path).unwrap_or_default();
    if !fresh && let Some(hex) = duo::kept_settings(&kept, &key) {
        keep(&kept_path, &kept, &duo::kept_with(&kept, &key, Some(&hex)));
        return Ok((hex, true));
    }
    let args: Vec<String> = std::iter::once("parse".to_string()).chain(flags.iter().cloned()).collect();
    let out = device.exec(&tool.path.display().to_string(), &args, &[]).map_err(err)?;
    let hex = duo::parsed_settings(&out.stdout, &out.stderr)?;
    keep(&kept_path, &kept, &duo::kept_with(&kept, &key, Some(&hex)));
    Ok((hex, false))
}

/// Whether the display tool's answer says the settings themselves were bad (`invalid:`, or
/// `unavailable:` when the runtime's struct changed size), so kept ones should be parsed again.
fn stale_settings(said: &str) -> bool {
    said.starts_with("invalid:") || said.starts_with("unavailable:")
}

/// Writes the kept settings when they changed. A cache: when it can't be written, the next fold
/// parses again.
fn keep(path: &Path, was: &str, now: &str) {
    if was == now {
        return;
    }
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("settings.{}.{n}", std::process::id()));
    if std::fs::write(&tmp, now).and_then(|()| std::fs::rename(&tmp, path)).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// SpringBoard's hinge pose lines, streamed while the hinge moves ([`duo::POSE_LOG_PREDICATE`]).
struct PoseLog {
    pid: i32,
    lines: Vec<String>,
    incoming: mpsc::Receiver<String>,
    reader: std::thread::JoinHandle<()>,
}

impl PoseLog {
    /// Starts an in-device `log stream` and waits (up to [`LOG_READY`]) for its first line, so
    /// the sweep's lines aren't missed; `None` when it can't start.
    fn start(device: &Device) -> Option<Self> {
        let args = ["stream", "--style", "compact", "--predicate", duo::POSE_LOG_PREDICATE].map(str::to_owned);
        let (pid, reader) = device.exec_stream("log", &args, &[]).ok()?;
        let (send, incoming) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(reader).lines().map_while(Result::ok) {
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        let mut lines = Vec::new();
        lines.extend(incoming.recv_timeout(LOG_READY).ok());
        Some(Self { pid, lines, incoming, reader })
    }

    /// The lines of the request the display tool process `tool_pid` made ([`gather`]).
    fn wait(&mut self, tool_pid: i32, deadline: Instant, quiet: Duration) -> Vec<String> {
        gather(&mut self.lines, &self.incoming, tool_pid, deadline, quiet)
    }

    /// Stops the stream. Its pid is signaled only while its reader still runs: a stream that
    /// exited (its output closed, so the reader finished) may have had its pid reused.
    fn stop(self) {
        if !self.reader.is_finished() {
            let _ = std::process::Command::new("/bin/kill").arg(self.pid.to_string()).status();
        }
        drop(self.incoming);
        let _ = self.reader.join();
    }
}

/// The lines of the request the display tool process `tool_pid` made ([`duo::request_lines`]), read
/// from `incoming` into `lines` until they say where it ended ([`duo::RequestState::Ended`]), until
/// `quiet` passes with no line while they show only the sweep's start
/// ([`duo::RequestState::Swept`]), or until `deadline`. What is already queued is read before each
/// look, so a line SpringBoard logged after the sweep's start is never left unread.
fn gather(lines: &mut Vec<String>, incoming: &mpsc::Receiver<String>, tool_pid: i32, deadline: Instant, quiet: Duration) -> Vec<String> {
    loop {
        lines.extend(incoming.try_iter());
        let now = Instant::now();
        let until = match duo::request_state(duo::request_lines(lines, tool_pid)) {
            duo::RequestState::Ended => break,
            duo::RequestState::Swept => (now + quiet).min(deadline),
            duo::RequestState::Open => deadline,
        };
        let Some(left) = until.checked_duration_since(now) else { break };
        match incoming.recv_timeout(left) {
            Ok(line) => lines.push(line),
            Err(_) => break,
        }
    }
    duo::request_lines(lines, tool_pid).to_vec()
}

/// The screen in use once the swap has landed ([`duo::settled`]: the screen in use `before` the
/// swap stays lit until the content moves), and what says so (`fold`'s `display_source`, #5970):
/// - `settled`: `lit` (the outer and the inner screen) showed it alone lit, where the fold was to end;
/// - `springboard`: `within` passed with both screens lit or both dark, and SpringBoard logged that its
///   transition ended on that screen (`moved_to`);
/// - `fallback`: `within` passed and neither says so. The screen is what [`duo::active`] makes of them.
fn settle(
    lit: impl Fn() -> (bool, bool),
    before: Screen,
    expected: Option<Screen>,
    moved_to: Option<Screen>,
    within: Duration,
) -> (Screen, &'static str) {
    let deadline = Instant::now() + within;
    loop {
        let (o, i) = lit();
        if let Some(screen) = duo::settled(before, expected, o, i) {
            return (screen, "settled");
        }
        if Instant::now() >= deadline {
            return match moved_to {
                Some(screen) if o == i => (screen, "springboard"),
                _ => (duo::active(o, i), "fallback"),
            };
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use serde_json::json;
    use sim_core::duo::{BOOK, Band, CLOSED, Fold, Motion, OPEN, Profile, Screen, TENT, logged_angle, logged_screen};
    use sim_core::hid::Orientation;

    use super::{NOT_CONTINUOUS, TurnOps, continuous_angle, continuous_answer, gather, request, rest, stale_settings, turn_by};

    /// A device for [`turn_by`]: the screen shows `shows` (after the relay or the sweep, as each
    /// is set to land), relay steps fail from the `fail_at`th call, and every call is recorded.
    #[derive(Default)]
    struct Fake {
        shows: Option<Orientation>,
        relay_lands: bool,
        sweep_lands: bool,
        fail_at: Option<usize>,
        rest: f64,
        holds: bool,
        relayed: Vec<Vec<sim_core::duo::RelayStep>>,
        swept: Vec<Orientation>,
    }

    impl TurnOps for Fake {
        fn relay(&mut self, steps: Vec<sim_core::duo::RelayStep>) -> Result<(), String> {
            let n = self.relayed.len();
            let orient = steps.iter().rev().find_map(|s| match s {
                sim_core::duo::RelayStep::Orient(o) => Some(*o),
                _ => None,
            });
            self.relayed.push(steps);
            if self.fail_at.is_some_and(|at| n >= at) {
                return Err("the relay exited".into());
            }
            if self.relay_lands {
                self.shows = orient.or(self.shows);
            }
            Ok(())
        }
        fn landed(&mut self, _want: Orientation, _within: Duration) -> Option<Orientation> {
            self.shows
        }
        fn resting(&mut self) -> Result<f64, String> {
            Ok(self.rest)
        }
        fn sweep(&mut self, told: Orientation) -> Result<(), String> {
            self.swept.push(told);
            if self.sweep_lands {
                self.shows = Some(sim_core::duo::mirrored(told));
            }
            self.holds = false;
            Ok(())
        }
        fn relay_holds(&mut self) -> bool {
            self.holds
        }
        fn mark_relay(&mut self) {
            self.holds = true;
        }
    }

    fn auto() -> (Vec<sim_core::duo::TurnPath>, Option<String>) {
        sim_core::duo::turn_plan(sim_core::duo::Via::Auto, None).expect("auto")
    }

    #[test]
    fn auto_turns_by_the_relay_when_the_screen_follows_it() {
        let mut fake = Fake { shows: Some(Orientation::Portrait), relay_lands: true, ..Fake::default() };
        let t = turn_by(&mut fake, auto(), Orientation::LandscapeRight, Screen::Outer, Some(Orientation::Portrait)).expect("turned");
        assert_eq!((t.path, t.shown, t.fallback, t.note), (sim_core::duo::TurnPath::Relay, Some(Orientation::LandscapeRight), None, None));
        assert_eq!(fake.relayed.len(), 1, "no takeover");
        assert!(fake.swept.is_empty());
        assert!(fake.holds, "the relay is known to hold the pose");
    }

    #[test]
    fn an_app_that_doesnt_turn_is_a_turn_with_a_note_not_a_fallback() {
        // The relay holds the pose and a portrait-only app (or the home screen) stays: no hinge
        // move, no sweep (#3191 review).
        let mut fake = Fake { shows: Some(Orientation::Portrait), holds: true, rest: CLOSED, ..Fake::default() };
        let t = turn_by(&mut fake, auto(), Orientation::LandscapeRight, Screen::Outer, Some(Orientation::Portrait)).expect("turned");
        assert_eq!((t.path, t.shown, t.fallback), (sim_core::duo::TurnPath::Relay, Some(Orientation::Portrait), None));
        assert!(t.note.as_deref().is_some_and(|n| n.contains("stays in portrait")), "{:?}", t.note);
        assert_eq!(fake.relayed.len(), 1, "no takeover");
        assert!(fake.swept.is_empty());
        // After a sweep the takeover runs once; an app that still stays is a note, and the relay
        // holds the pose from then on.
        let mut fake = Fake { shows: Some(Orientation::Portrait), rest: CLOSED, ..Fake::default() };
        let t = turn_by(&mut fake, auto(), Orientation::LandscapeRight, Screen::Outer, Some(Orientation::Portrait)).expect("turned");
        assert_eq!((t.path, t.fallback.is_none(), t.note.is_some()), (sim_core::duo::TurnPath::Relay, true, true));
        assert_eq!(fake.relayed.len(), 2, "the orientation, then the takeover");
        assert!(fake.swept.is_empty() && fake.holds);
    }

    #[test]
    fn auto_falls_back_to_the_sweep_and_says_why() {
        // Mid-way the takeover can't move the relay's hinge: the sweep turns it, telling the tool
        // the cover screen's swapped landscape.
        let mut fake = Fake { shows: Some(Orientation::Portrait), sweep_lands: true, rest: BOOK, ..Fake::default() };
        let t = turn_by(&mut fake, auto(), Orientation::LandscapeRight, Screen::Outer, Some(Orientation::Portrait)).expect("turned");
        assert_eq!((t.path, t.shown, t.note), (sim_core::duo::TurnPath::Sweep, Some(Orientation::LandscapeRight), None));
        assert!(t.fallback.as_deref().is_some_and(|f| f.contains("between closed and open")), "{:?}", t.fallback);
        assert_eq!(fake.swept, [Orientation::LandscapeLeft]);
        // A sweep the app doesn't follow says so too.
        let sweep = sim_core::duo::turn_plan(sim_core::duo::Via::Sweep, None).expect("sweep");
        let mut fake = Fake { shows: Some(Orientation::LandscapeRight), ..Fake::default() };
        let t = turn_by(&mut fake, sweep, Orientation::PortraitUpsideDown, Screen::Outer, None).expect("swept");
        assert!(t.note.as_deref().is_some_and(|n| n.contains("stays in landscape-right")), "{:?}", t.note);
        // A relay that fails outright falls back too, and says so.
        let mut fake = Fake { shows: Some(Orientation::Portrait), sweep_lands: true, fail_at: Some(0), ..Fake::default() };
        let t = turn_by(&mut fake, auto(), Orientation::Portrait, Screen::Inner, None).expect("turned");
        assert_eq!(t.path, sim_core::duo::TurnPath::Sweep);
        assert!(t.fallback.as_deref().is_some_and(|f| f.contains("the relay exited")), "{:?}", t.fallback);
        // Both paths failing is the last one's error.
        let mut fake = Fake { fail_at: Some(0), rest: BOOK, ..Fake::default() };
        let relay = sim_core::duo::turn_plan(sim_core::duo::Via::Relay, None).expect("relay");
        assert!(turn_by(&mut fake, relay, Orientation::Portrait, Screen::Inner, None).is_err());
    }

    #[test]
    fn a_failed_takeover_puts_the_hinge_back_at_its_end() {
        let relay = sim_core::duo::turn_plan(sim_core::duo::Via::Relay, None).expect("relay");
        for end in [CLOSED, OPEN] {
            let mut fake = Fake { shows: Some(Orientation::Portrait), fail_at: Some(1), rest: end, ..Fake::default() };
            let e = turn_by(&mut fake, relay.clone(), Orientation::LandscapeLeft, Screen::Inner, None).expect_err("relay only");
            assert!(e.contains("the relay exited"), "{e}");
            assert_eq!(fake.relayed.last().map(Vec::as_slice), Some(&[sim_core::duo::RelayStep::Angle(end)][..]), "back at {end}");
            assert!(fake.swept.is_empty(), "via relay never sweeps");
        }
    }

    #[test]
    fn a_continuous_fold_takes_an_angle_alone() {
        assert_eq!(continuous_angle(&json!({"device": "d", "angle": 30, "continuous": true})), Ok(30.0));
        assert_eq!(continuous_angle(&json!({"angle": 120.5, "posture": null})), Ok(120.5), "a null option is no option");
        assert!(continuous_angle(&json!({"continuous": true})).expect_err("no angle").contains("needs `angle`"));
        assert!(continuous_angle(&json!({"angle": "flat"})).expect_err("text").contains("number of degrees"));
        for name in NOT_CONTINUOUS {
            let mut p = json!({"angle": 90});
            p[*name] = json!("x");
            let e = continuous_angle(&p).expect_err(name);
            assert!(e.starts_with(&format!("`{name}` is the display tool's")), "{e}");
        }
    }

    #[test]
    fn a_continuous_answer_names_the_degrees_sent_and_their_posture() {
        let a = continuous_answer(29.6, 30, None);
        assert_eq!(a, json!({"angle": 30, "target": 29.6, "posture": "half-opened", "continuous": true}));
        assert_eq!(continuous_answer(-5.0, 0, None)["posture"], "closed");
        assert_eq!(continuous_answer(-5.0, 0, Some(4))["held_s"], 4);
        assert_eq!(continuous_answer(500.0, 180, None)["posture"], "opened");
    }

    #[test]
    fn a_bare_fold_keeps_its_old_parameters_and_gets_the_realistic_defaults() {
        let fold = request(&json!({"device": "d", "posture": "opened"})).expect("fold");
        assert_eq!((fold.target.angle, fold.duration, fold.profile, fold.motion), (180.0, None, Profile::Continuous, Motion::Sweep));
        assert_eq!(request(&json!({"folded": true})).expect("folded").target.angle, 0.0);
        assert_eq!(request(&json!({"angle": 42.5})).expect("angle").target.angle, 42.5);
    }

    #[test]
    fn the_new_options_reach_the_fold() {
        let fold = request(&json!({"posture": "tent", "duration": 1.25, "profile": "fade"})).expect("fold");
        assert_eq!((fold.target.angle, fold.target.orientation), (TENT, Some(Orientation::LandscapeRight)));
        assert_eq!((fold.duration, fold.profile), (Some(1.25), Profile::Fade));
        let hand = request(&json!({"folded": false, "motion": "hand", "band": "slow", "orientation": "portrait"})).expect("hand");
        assert_eq!((hand.motion, hand.band, hand.target.orientation), (Motion::Hand, Band::Slow, Some(Orientation::Portrait)));
        let upright = request(&json!({"posture": "laptop", "orientation": "portrait"})).expect("laptop upright");
        assert_eq!(
            upright.target.posture_at(sim_core::duo::BOOK),
            "half-opened",
            "an orientation override reports what the device ends up in"
        );
        let level = request(&json!({"posture": "laptop", "orientation": "landscape-right"})).expect("laptop level");
        assert_eq!(level.target.posture_at(sim_core::duo::BOOK), "laptop");
        assert!(request(&json!({"folded": false, "duration": "fast"})).expect_err("type").contains("number of seconds"));
        assert!(request(&json!({"folded": false, "orientation": "sideways"})).expect_err("orientation").contains("unknown orientation"));
        assert!(request(&json!({"folded": false, "band": "fast"})).expect_err("band without hand").contains("motion `hand`"));
    }

    const STALL_BOOK: &str =
        "15:10:01.000 Df SpringBoard[11248:1] [com.apple.SpringBoard:DevicePose] Hinge stalled at 100.00°; swap boundary 20.0° -> 85.0°";
    const CANCEL_TENT: &str = "15:11:02.000 Df SpringBoard[11248:1] [com.apple.SpringBoard:DisplayContentMode] CANCELLED:     .cover:pri .inner:aux | 70.0° (0.39 fold:0.00): closed [device:Lr cover:Ll]";

    const NOW: u64 = 1_800_000_000;
    const DAYS_5: u64 = 5 * 86_400;

    /// A log with nothing in it, whatever span is read.
    fn quiet(_: u64) -> Result<String, String> {
        Ok(String::new())
    }

    /// `lines` for a read of at least `min_s` seconds back, nothing for a shorter one.
    fn log_from(min_s: u64, lines: &str) -> impl FnMut(u64) -> Result<String, String> + '_ {
        move |secs| Ok(if secs >= min_s { lines.to_owned() } else { String::new() })
    }

    #[test]
    fn a_duo_rotate_rests_where_simee_left_the_hinge_then_where_springboard_logged_it() {
        // Kept by the last fold or turn under this SpringBoard: only the seconds since are read.
        let kept = |a: f64| Some((a, NOW - 5));
        assert_eq!(rest(kept(BOOK), NOW, 600, quiet, 11248, || Some(OPEN)), Ok(BOOK));
        assert_eq!(rest(kept(BOOK), NOW, 600, quiet, 11248, || None), Ok(BOOK), "no lit verdict: the kept pose stands");
        assert_eq!(rest(kept(TENT), NOW, 600, quiet, 11248, || Some(CLOSED)), Ok(TENT), "the cover lit at a tent is no contradiction");
        // `simee fold duo half-opened`, then the kept file is gone: the log's last pose, 100°.
        assert_eq!(rest(None, NOW, 600, |_| Ok(STALL_BOOK.to_owned()), 11248, || Some(OPEN)), Ok(BOOK), "the log before the lit screen");
        // After a tent (cover screen in use, 70°): still 70°, not closed.
        let tent = format!("{STALL_BOOK}\n{CANCEL_TENT}\n");
        assert_eq!(rest(None, NOW, 600, |_| Ok(tent.clone()), 11248, || Some(CLOSED)), Ok(TENT));
        assert_eq!(Fold::turn(TENT, Orientation::Portrait).args()[1], "-position=0.3889");
    }

    #[test]
    fn a_kept_pose_the_lit_screen_contradicts_is_dropped_and_the_log_read() {
        // Kept 100° (inner), but another tool closed the hinge since: the outer screen is lit.
        let closed_since = format!(
            "{STALL_BOOK}\n15:20:00.000 Df SpringBoard[11248:1] [com.apple.SpringBoard:DevicePose] 0.0° (0.00 fold:0.00): fullyClosed\n"
        );
        let angle = rest(Some((BOOK, NOW - 3000)), NOW, 600, |_| Ok(closed_since.clone()), 11248, || Some(CLOSED));
        assert_eq!(angle, Ok(CLOSED), "the rotate doesn't sweep to the stale 100: the log's closed pose");
        // Nothing in the log: the lit screen's own answer, closed.
        assert_eq!(rest(Some((BOOK, NOW)), NOW, 600, quiet, 11248, || Some(CLOSED)), Ok(CLOSED));
        // The other way: kept closed, inner lit.
        assert_eq!(rest(Some((CLOSED, NOW)), NOW, 600, quiet, 11248, || Some(OPEN)), Ok(OPEN));
    }

    #[test]
    fn a_pose_line_newer_than_the_kept_pose_wins() {
        // Kept 180 at t, another tool folded to 100° (the inner screen is still lit) at t+5.
        let newer = format!("{STALL_BOOK}\n");
        let asked = std::cell::Cell::new(0);
        let show = |secs: u64| {
            asked.set(secs);
            Ok(newer.clone())
        };
        assert_eq!(rest(Some((OPEN, NOW - 60)), NOW, 4000, show, 11248, || Some(OPEN)), Ok(BOOK));
        assert_eq!(asked.get(), 60, "only the time since it was kept is read");
        // No line since: the kept pose stands. A read that fails leaves it standing too.
        assert_eq!(rest(Some((OPEN, NOW - 60)), NOW, 4000, quiet, 11248, || Some(OPEN)), Ok(OPEN));
        assert_eq!(rest(Some((OPEN, NOW - 60)), NOW, 4000, |_| Err("log".to_owned()), 11248, || Some(OPEN)), Ok(OPEN));
        // Another SpringBoard's line is not newer news.
        assert_eq!(rest(Some((OPEN, NOW - 60)), NOW, 4000, |_| Ok(newer.clone()), 99, || Some(OPEN)), Ok(OPEN));
    }

    #[test]
    fn a_pose_kept_long_ago_reads_the_hour_first_and_the_time_since_only_when_the_hour_is_quiet() {
        let kept = Some((OPEN, NOW - DAYS_5));
        let line = format!("{STALL_BOOK}\n");
        // A pose in the past hour: that read answers, nothing older is read.
        let asked = std::cell::RefCell::new(Vec::new());
        let show = |secs: u64| {
            asked.borrow_mut().push(secs);
            Ok(line.clone())
        };
        assert_eq!(rest(kept, NOW, DAYS_5 + 60, show, 11248, || Some(OPEN)), Ok(BOOK));
        assert_eq!(*asked.borrow(), [3600], "capped at the hour");
        // The line is older than the hour but newer than the kept pose: the time since is read once.
        let asked = std::cell::RefCell::new(Vec::new());
        let mut log = log_from(3601, &line);
        let show = |secs: u64| {
            asked.borrow_mut().push(secs);
            log(secs)
        };
        assert_eq!(rest(kept, NOW, DAYS_5 + 60, show, 11248, || Some(OPEN)), Ok(BOOK));
        assert_eq!(*asked.borrow(), [3600, DAYS_5], "the hour, then since it was kept");
        // Nothing since it was kept: it stands. A failed longer read leaves it standing too.
        assert_eq!(rest(kept, NOW, DAYS_5 + 60, quiet, 11248, || Some(OPEN)), Ok(OPEN));
        let failing = |secs: u64| if secs > 3600 { Err("log".to_owned()) } else { Ok(String::new()) };
        assert_eq!(rest(kept, NOW, DAYS_5 + 60, failing, 11248, || Some(OPEN)), Ok(OPEN));
    }

    #[test]
    fn a_long_running_springboard_with_a_quiet_hour_is_read_over_its_whole_life_before_the_lit_screen() {
        // Up five days, nothing in the last hour, an older 100° pose (inner screen lit).
        let older = format!("{STALL_BOOK}\n");
        let asked = std::cell::RefCell::new(Vec::new());
        let mut log = log_from(3601, &older);
        let show = |secs: u64| {
            asked.borrow_mut().push(secs);
            log(secs)
        };
        assert_eq!(rest(None, NOW, DAYS_5, show, 11248, || Some(OPEN)), Ok(BOOK), "100, not the lit screen's 180");
        assert_eq!(*asked.borrow(), [3600, DAYS_5], "the hour, then the whole life");
        // The whole life holds nothing either: now the lit screen decides.
        let asked = std::cell::Cell::new(0);
        let counted = |secs: u64| {
            asked.set(asked.get() + 1);
            quiet(secs)
        };
        assert_eq!(rest(None, NOW, DAYS_5, counted, 11248, || Some(OPEN)), Ok(OPEN));
        assert_eq!(asked.get(), 2);
        // Up less than the hour: that read was the whole life, so no second read.
        let asked = std::cell::Cell::new(0);
        let counted = |secs: u64| {
            asked.set(asked.get() + 1);
            quiet(secs)
        };
        assert_eq!(rest(None, NOW, 3600, counted, 11248, || Some(CLOSED)), Ok(CLOSED));
        assert_eq!(asked.get(), 1);
        // A kept pose skips both the hour and the life.
        assert_eq!(rest(Some((TENT, NOW)), NOW, DAYS_5, quiet, 11248, || Some(CLOSED)), Ok(TENT));
    }

    #[test]
    fn concurrent_pose_writers_lose_no_line() {
        let dir = sim_core::scratch::Scratch::new("simee-poses");
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("duo-poses");
        let udids: Vec<String> = (0..8).map(|i| format!("UDID-{i}")).collect();
        std::thread::scope(|s| {
            for (i, udid) in udids.iter().enumerate() {
                let path = &path;
                s.spawn(move || {
                    for round in 0..20 {
                        let key = sim_core::duo::KeptPose { udid, springboard: 100 + i as i32, started_s: 5 };
                        super::remember_pose_in(path, &key, Some(f64::from(round)));
                    }
                });
            }
        });
        let text = std::fs::read_to_string(&path).expect("file");
        for (i, udid) in udids.iter().enumerate() {
            let key = sim_core::duo::KeptPose { udid, springboard: 100 + i as i32, started_s: 5 };
            assert_eq!(sim_core::duo::kept_pose(&text, &key), Some(19.0), "{udid}'s last write survives");
        }
    }

    #[test]
    fn a_fresh_springboard_with_no_pose_rests_where_the_lit_screen_says() {
        // The lines are an earlier boot's SpringBoard (the log outlives it): not this one's hinge.
        let earlier = || Ok(format!("{STALL_BOOK}\n{CANCEL_TENT}\n"));
        assert_eq!(
            rest(None, NOW, 600, |_| earlier(), 30001, || Some(OPEN)),
            Ok(OPEN),
            "inner lit: open flat, so the turn doesn't move it"
        );
        assert_eq!(rest(None, NOW, 600, quiet, 30001, || Some(CLOSED)), Ok(CLOSED), "outer lit: closed");
        let err = rest(None, NOW, 600, quiet, 30001, || None).expect_err("both lit");
        assert!(err.contains("neither screen alone is lit"), "{err}");
        assert!(rest(None, NOW, 600, |_| Err("log: not found".to_owned()), 1, || Some(OPEN)).expect_err("no log").contains("not found"));
    }

    #[test]
    fn only_a_rejection_of_the_settings_heals_kept_ones() {
        assert!(stale_settings("invalid: swap settings are 64 bytes of hex"));
        assert!(stale_settings("unavailable: SpringBoard's swap takes 72-byte settings"));
        assert!(!stale_settings("timeout: SpringBoard didn't answer within 30 s"), "a second send would move the hinge again");
        assert!(!stale_settings("refused: busy"));
    }

    fn fixture(name: &str) -> Vec<String> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/duo").join(name);
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display())).lines().map(str::to_owned).collect()
    }

    /// `lines` through the loop `PoseLog::wait` runs, all already queued, then the stream held open.
    fn gathered(lines: &[String], pid: i32, quiet: Duration) -> (Vec<String>, Duration) {
        let (tx, rx) = mpsc::channel();
        lines.iter().for_each(|l| tx.send(l.clone()).expect("send"));
        let started = Instant::now();
        let mut seen = Vec::new();
        let got = gather(&mut seen, &rx, pid, Instant::now() + Duration::from_secs(3), quiet);
        drop(tx);
        (got, started.elapsed())
    }

    #[test]
    fn a_fold_says_whether_its_screen_was_read() {
        use Screen::{Inner, Outer};
        let at = |lit: (bool, bool), expected, moved_to| super::settle(|| lit, Outer, expected, moved_to, Duration::ZERO);
        assert_eq!(at((false, true), Some(Inner), None), (Inner, "settled"));
        assert_eq!(at((false, true), None, None), (Inner, "settled"), "no screen expected, and it changed");
        for lit in [(true, true), (false, false)] {
            assert_eq!(at(lit, Some(Inner), None), (Outer, "fallback"), "{lit:?}");
            assert_eq!(at(lit, Some(Inner), Some(Inner)), (Inner, "springboard"), "{lit:?}");
        }
        assert_eq!(at((true, false), Some(Inner), Some(Inner)), (Outer, "fallback"), "the outer screen is still the lit one");
        // Both lit at first, then the inner one alone: the swap landed in time.
        let reads = std::cell::Cell::new(0);
        let lands = || {
            reads.set(reads.get() + 1);
            (reads.get() < 3, true)
        };
        assert_eq!(super::settle(lands, Outer, Some(Inner), None, Duration::from_secs(30)), (Inner, "settled"));
    }

    #[test]
    fn a_fold_waits_past_its_sweep_s_start_for_the_transition_s_end() {
        // `fold closed` from open flat, iOS 27.2, as SpringBoard logged it: request, sweep,
        // STARTING, poses, COMPLETED. Queued at once, the loop used to stop at the sweep.
        let close = fixture("close-from-open.log");
        let (got, took) = gathered(&close, 72503, Duration::from_secs(2));
        assert_eq!(got.len(), close.len(), "every line through COMPLETED");
        assert!(took < Duration::from_secs(1), "COMPLETED ends it, not the quiet gap: {took:?}");
        assert_eq!(logged_angle(got.iter().map(String::as_str)), Some(CLOSED));
        assert_eq!(logged_screen(Screen::Inner, got.iter().map(String::as_str)), Some(Screen::Outer));
    }

    /// The pids of the display tool requests in `lines`, in order.
    fn tool_pids(lines: &[String]) -> Vec<i32> {
        lines
            .iter()
            .filter_map(|l| l.split_once("displaytool-1c7:").and_then(|(_, r)| r.split_once(';')).and_then(|(p, _)| p.parse().ok()))
            .collect()
    }

    #[test]
    fn closed_to_half_opened_reports_the_inner_screen_from_springboard_s_lines() {
        // `fold closed` (already closed: 0 -> 0) then `fold half-opened`, iOS 27.2, 2026-11-29:
        // sweep, STARTING 25 ms later, COMPLETED .inner:pri 0.8 s later. With the sweep ending the
        // wait this read the outer screen (the screen before) and waited out the 3 s settle.
        let half = fixture("half-opened-from-closed.log");
        let pids = tool_pids(&half);
        let (got, _) = gathered(&half, pids[1], Duration::from_secs(2));
        assert!(got.last().is_some_and(|l| l.contains("COMPLETED:")), "{:?}", got.last());
        assert_eq!(logged_screen(Screen::Outer, got.iter().map(String::as_str)), Some(Screen::Inner));
        assert_eq!(logged_angle(got.iter().map(String::as_str)), Some(BOOK));
        // The baseline's own request (0 -> 0) moved no content: only its sweep, after the quiet gap.
        let (got, _) = gathered(&half, pids[0], Duration::from_millis(100));
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(logged_angle(got.iter().map(String::as_str)), None);
    }

    #[test]
    fn lines_that_arrive_after_the_sweep_s_start_are_still_read() {
        // The stream delivers the sweep's start first, the transition's lines later.
        let close = fixture("close-from-open.log");
        let (tx, rx) = mpsc::channel();
        tx.send(close[0].clone()).expect("request");
        tx.send(close[1].clone()).expect("sweep");
        let rest = close[2..].to_vec();
        let feeder = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            for line in rest {
                tx.send(line).expect("line");
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let mut seen = Vec::new();
        let got = gather(&mut seen, &rx, 72503, Instant::now() + Duration::from_secs(3), Duration::from_millis(400));
        feeder.join().expect("feeder");
        assert!(got.last().is_some_and(|l| l.contains("COMPLETED:")), "{:?}", got.last());
    }

    #[test]
    fn a_sweep_that_moves_no_content_ends_after_a_quiet_gap_with_the_requested_angle() {
        // A turn at 100°: request, deferrals, `absoluteSweeping (100.0 -> 100.0 ...)` and nothing more.
        let turn = fixture("turn-at-book.log");
        let (got, took) = gathered(&turn, tool_pids(&turn)[0], Duration::from_millis(200));
        assert!(got.iter().any(|l| l.contains("absoluteSweeping")), "{got:?}");
        assert!((Duration::from_millis(200)..Duration::from_secs(2)).contains(&took), "the quiet gap, not the deadline: {took:?}");
        assert_eq!(logged_angle(got.iter().map(String::as_str)), None, "no end line: `angle_source` is `requested`");
    }
}
