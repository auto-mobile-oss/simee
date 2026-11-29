//! `fold` on iOS: the iPhone Duo's hinge ([`sim_core::duo`]). An in-device program
//! (`native/displaytool.m`, built on first use and cached) asks SpringBoard to sweep its synthetic
//! hinge to the angle asked for, or to replay its hand recording of the real device; SpringBoard
//! moves the content to the other screen when the hinge crosses its swap boundary, and the answer
//! says which screen shows it then and the angle SpringBoard logged last.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::duo::{self, Screen};
use sim_core::hid::Orientation;
use sim_coresim::{Device, Display, ExecOutput};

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
/// transition is cancelled 1.3 s after the hinge stalls (iOS 27.2), so 3 s leaves room on a
/// loaded host. Lines that say it sooner end the wait sooner.
const POSE_WAIT: Duration = Duration::from_secs(3);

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

/// The display tool for the device's simulator SDK, built on first use.
fn tool(device: &Device) -> Result<Tool, String> {
    let runtime = device.info().runtime_id;
    let sdk = sim_netshape::Sdk::for_runtime(&runtime)?;
    let dir = sim_netshape::cache_dir();
    std::fs::create_dir_all(&dir).map_err(err)?;
    let plist = dir.join("displaytool.entitlements");
    std::fs::write(&plist, ENTITLEMENTS).map_err(|e| format!("{}: {e}", plist.display()))?;
    let section = format!("-Wl,-sectcreate,__TEXT,__entitlements,{}", plist.display());
    // The entitlements are part of the build: other ones make another tool.
    let source = format!("{SOURCE}\n/* entitlements:\n{ENTITLEMENTS}*/\n");
    let path = sim_netshape::objc_tool(sdk, "displaytool", &source, &["-framework", "Foundation", &section])?;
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
    let mut target = duo::target(opt_bool(p, "folded")?, p.get("angle").and_then(Value::as_f64), str_param(p, "posture"))?;
    if let Some(o) = opt_orientation(p)? {
        target.orientation = Some(o);
    }
    let duration = match p.get("duration") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_f64().ok_or_else(|| format!("`duration` must be a number of seconds, not {v}"))?),
    };
    let band = str_param(p, "band").map(|b| duo::Band::parse(Some(b))).transpose()?;
    duo::Fold::new(target, duration, duo::Profile::parse(str_param(p, "profile"))?, duo::Motion::parse(str_param(p, "motion"))?, band)
}

/// `fold` for an iPhone Duo ([`request`]). Answers with the angle SpringBoard left the hinge at
/// (`angle`; the one asked for, `target`, when it doesn't say) and its posture, whether the device
/// shows its outer screen, the screen in use (`display`) with its size, the space tap, swipe and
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
    let tool = tool(device)?;
    let flags = fold.args();
    // Parsed before the hinge moves and the pose log starts: a first parse takes seconds.
    let (settings, kept) = settings(device, &tool, &flags, false)?;
    if let Some(o) = fold.turn_first() {
        // A replay's settings carry no orientation: a sweep to where the hinge is carries it.
        turn(device, &tool, o)?;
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
            let lines = log.wait(out.pid, Instant::now() + POSE_WAIT);
            log.stop();
            lines
        }
        None => Vec::new(),
    };
    let logged = duo::logged_angle(lines.iter().map(String::as_str));
    // At either end the angle says which screen; between, SpringBoard's lines do.
    let expected = duo::expected_screen(fold.target.angle).or_else(|| duo::logged_screen(before, lines.iter().map(String::as_str)));
    let screen = settle(&outer, &inner, before, expected);
    let angle = logged.unwrap_or(fold.target.angle);
    if folded.is_some_and(|f| f != (screen == Screen::Outer)) {
        return Err(format!(
            "SpringBoard moved the hinge but the {} screen still shows the device; it may not serve simee's display tool on {}",
            screen.as_str(),
            info.runtime_id
        ));
    }
    let shown = if screen == Screen::Inner { &inner } else { &outer };
    let (width, height) = shown.size().map_err(err)?;
    let hand = fold.motion == duo::Motion::Hand;
    Ok(json!({
        "angle": angle,
        "angle_source": if logged.is_some() { "springboard" } else { "requested" },
        "target": fold.target.angle,
        "posture": duo::posture(angle),
        "folded": screen == Screen::Outer,
        "display": screen.as_str(),
        "width": width,
        "height": height,
        "motion": fold.motion.as_str(),
        "profile": if hand { Value::Null } else { json!(fold.profile.as_str()) },
        "band": if hand { json!(fold.band.as_str()) } else { Value::Null },
        "duration": fold.duration,
        "orientation": fold.target.orientation.map(|o| o.as_str()),
        "seconds": (swept.as_secs_f64() * 1000.0).round() / 1000.0,
    }))
}

/// `rotate` on an iPhone Duo: tells SpringBoard the device's orientation with a sweep to where the
/// hinge already is, so the hinge doesn't move. SpringBoard ignores the simulator's orientation
/// event for the inner screen (#880), and once a fold has carried an orientation it keeps that one
/// over the event on either screen; the sweep's settings reach both.
pub fn rotate(device: &Device, orientation: Orientation) -> Result<(), String> {
    let tool = tool(device)?;
    turn(device, &tool, orientation)
}

/// Sends SpringBoard `orientation` with a sweep to where SpringBoard says the hinge rests
/// ([`resting_angle`]): the display tool can't send an orientation without a position (a swap
/// with none goes to the other screen), so the position is the hinge's own.
fn turn(device: &Device, tool: &Tool, orientation: Orientation) -> Result<(), String> {
    let fold = turn_to(|window| springboard_log(device, window), orientation)?;
    let flags = fold.args();
    let (settings, kept) = settings(device, tool, &flags, false)?;
    send(device, tool, &flags, settings, kept).map(drop).map_err(|e| format!("rotate: {e}"))
}

/// The sweep that turns a Duo to `orientation` without moving its hinge, from SpringBoard's log as
/// `show` reads it over a window ([`duo::REST_WINDOWS`]).
fn turn_to(show: impl FnMut(&str) -> Result<String, String>, orientation: Orientation) -> Result<duo::Fold, String> {
    resting_angle(show).map(|angle| duo::Fold::turn(angle, orientation))
}

/// Where SpringBoard says the hinge rests ([`duo::resting_angle`]), read from its log over the
/// short window first and the long one when that has no pose. SpringBoard logs one at boot, at
/// the end of every fold and on every turn, so a pose is there unless the device sat a day
/// untouched; then the turn is refused rather than guessed (a guess moves the hinge).
fn resting_angle(mut show: impl FnMut(&str) -> Result<String, String>) -> Result<f64, String> {
    for window in duo::REST_WINDOWS {
        if let Some(angle) = duo::resting_angle(show(window)?.lines()) {
            return Ok(angle);
        }
    }
    let last = duo::REST_WINDOWS[duo::REST_WINDOWS.len() - 1];
    Err(format!(
        "rotate: SpringBoard hasn't logged where the hinge rests in the last {last}, and turning a Duo sweeps to it; fold it to a posture first (`simee fold <device> half-opened`)"
    ))
}

/// SpringBoard's pose lines over the last `window` of the device's log (`log show`, in the device).
fn springboard_log(device: &Device, window: &str) -> Result<String, String> {
    let args = ["show", "--last", window, "--style", "compact", "--predicate", duo::POSE_LOG_PREDICATE].map(str::to_owned);
    device.exec("log", &args, &[]).map(|out| out.stdout).map_err(err)
}

/// Sends the display tool's verb (`flags[0]`) with the settings `hex`. Settings that came from the kept file
/// (`kept`) and didn't work are dropped and parsed again, once: a kept line that a runtime no
/// longer takes heals instead of failing every later fold.
fn send(device: &Device, tool: &Tool, flags: &[String], hex: String, kept: bool) -> Result<ExecOutput, String> {
    let run = |hex: String| device.exec(&tool.path.display().to_string(), &[flags[0].clone(), hex], &[]).map_err(err);
    let out = run(hex)?;
    match duo::tool_finished(&out.stdout, &out.stderr) {
        Ok(()) => Ok(out),
        Err(_) if kept => {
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

    /// The lines of the request the display tool process `tool_pid` made ([`duo::request_lines`]),
    /// once they say where it ended ([`duo::request_done`]) or at `deadline`.
    fn wait(&mut self, tool_pid: i32, deadline: Instant) -> Vec<String> {
        while !duo::request_done(duo::request_lines(&self.lines, tool_pid)) {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else { break };
            match self.incoming.recv_timeout(left) {
                Ok(line) => self.lines.push(line),
                Err(_) => break,
            }
        }
        duo::request_lines(&self.lines, tool_pid).to_vec()
    }

    /// Stops the stream. Its pid is signalled only while its reader still runs: a stream that
    /// exited (its output closed, so the reader finished) may have had its pid reused.
    fn stop(self) {
        if !self.reader.is_finished() {
            let _ = std::process::Command::new("/bin/kill").arg(self.pid.to_string()).status();
        }
        drop(self.incoming);
        let _ = self.reader.join();
    }
}

/// The screen in use once the swap has landed ([`duo::settled`]: the screen in use `before` the
/// swap stays lit until the content moves), else, after [`SETTLE`], what [`duo::active`] says.
fn settle(outer: &Display, inner: &Display, before: Screen, expected: Option<Screen>) -> Screen {
    let deadline = Instant::now() + SETTLE;
    loop {
        let (o, i) = (outer.lit(), inner.lit());
        if let Some(screen) = duo::settled(before, expected, o, i) {
            return screen;
        }
        if Instant::now() >= deadline {
            return duo::active(o, i);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use sim_core::duo::{Band, Motion, Profile, TENT};
    use sim_core::hid::Orientation;

    use super::{request, resting_angle, turn_to};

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
        assert!(request(&json!({"folded": false, "duration": "fast"})).expect_err("type").contains("number of seconds"));
        assert!(request(&json!({"folded": false, "orientation": "sideways"})).expect_err("orientation").contains("unknown orientation"));
        assert!(request(&json!({"folded": false, "band": "fast"})).expect_err("band without hand").contains("motion `hand`"));
    }

    /// SpringBoard's log as `log show` answers over each window, from canned lines; records the windows read.
    fn log<'a>(
        by_window: &'a [(&'a str, &'a str)],
        read: &'a std::cell::RefCell<Vec<String>>,
    ) -> impl FnMut(&str) -> Result<String, String> + 'a {
        move |window| {
            read.borrow_mut().push(window.to_owned());
            Ok(by_window.iter().find(|(w, _)| *w == window).map_or("", |(_, lines)| lines).to_owned())
        }
    }

    const STALL_BOOK: &str =
        "15:10:01.000 Df SpringBoard[11248:1] [com.apple.SpringBoard:DevicePose] Hinge stalled at 100.00°; swap boundary 20.0° -> 85.0°";
    const CANCEL_TENT: &str = "15:11:02.000 Df SpringBoard[11248:1] [com.apple.SpringBoard:DisplayContentMode] CANCELLED:     .cover:pri .inner:aux | 70.0° (0.39 fold:0.00): closed [device:Lr cover:Ll]";

    #[test]
    fn a_duo_rotate_sweeps_to_where_springboard_says_the_hinge_rests() {
        // `simee fold duo half-opened` in one process, then `simee rotate duo` in another: nothing in
        // memory, and the outer screen may be lit; the hinge stays at 100°, not 0° or 180°.
        let read = std::cell::RefCell::new(Vec::new());
        let book = [("3m", STALL_BOOK)];
        let turn = turn_to(log(&book, &read), Orientation::LandscapeLeft).expect("turn");
        assert_eq!(turn.args(), ["swap", "-position=0.5556", "-deviceOrientation=landscapeLeft", "-continuous", "-wait"]);
        assert_eq!(*read.borrow(), ["3m"], "the short window had the pose");
        // After a tent (cover screen in use, 70°): still 70°, not closed.
        let tent = format!("{STALL_BOOK}\n{CANCEL_TENT}\n");
        let turn = turn_to(log(&[("3m", tent.as_str())], &read), Orientation::Portrait).expect("turn");
        assert_eq!(turn.target.angle, 70.0);
        assert!(turn.args().contains(&"-position=0.3889".to_owned()));
    }

    #[test]
    fn an_old_pose_is_read_from_the_long_window_and_none_refuses_the_turn() {
        let read = std::cell::RefCell::new(Vec::new());
        let old = [("3m", "Timestamp               Ty Process[PID:TID]\n"), ("24h", CANCEL_TENT)];
        assert_eq!(resting_angle(log(&old, &read)), Ok(70.0));
        assert_eq!(*read.borrow(), ["3m", "24h"]);
        let silent = std::cell::RefCell::new(Vec::new());
        let err = resting_angle(log(&[], &silent)).expect_err("no pose");
        assert!(err.contains("hasn't logged where the hinge rests"), "{err}");
        assert!(resting_angle(|_: &str| Err("log: not found".to_owned())).expect_err("no log").contains("not found"));
    }

    #[test]
    fn docs_api_md_carries_the_fold_row() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let Ok(api) = std::fs::read_to_string(root.join("docs/api.md")) else {
            eprintln!("skipped: not in the simee workspace, so docs/api.md isn't here");
            return;
        };
        let (_, params, doc) = crate::METHODS.iter().find(|(name, ..)| *name == "fold").expect("in the table");
        let row = format!("| `fold` | Android, iOS | {} | {} |", params.replace('|', "\\|"), doc.replace('|', "\\|"));
        assert!(api.lines().any(|l| l == row), "docs/api.md's row for `fold` differs from METHODS; it should be\n{row}");
    }
}
