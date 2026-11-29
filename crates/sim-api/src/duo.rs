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
use sim_coresim::{Device, Display};

use crate::params::{err, opt_bool, opt_orientation, str_param};

/// The in-device display tool's source.
const SOURCE: &str = include_str!("../native/displaytool.m");
/// The entitlement SpringBoard's display tool service asks its clients for, linked into the tool.
const ENTITLEMENTS: &str = include_str!("../native/displaytool.entitlements");
/// How long the content may take to land on the other screen after SpringBoard's reply.
const SETTLE: Duration = Duration::from_secs(3);
/// How long to wait for SpringBoard's pose log to start before moving the hinge anyway.
const LOG_READY: Duration = Duration::from_secs(1);
/// How long SpringBoard's last pose lines may trail its reply.
const LOG_TAIL: Duration = Duration::from_millis(250);

/// The display tool for the device's simulator SDK, built on first use.
fn tool(device: &Device) -> Result<PathBuf, String> {
    let sdk = sim_netshape::Sdk::for_runtime(&device.info().runtime_id)?;
    let dir = sim_netshape::cache_dir();
    std::fs::create_dir_all(&dir).map_err(err)?;
    let plist = dir.join("displaytool.entitlements");
    std::fs::write(&plist, ENTITLEMENTS).map_err(|e| format!("{}: {e}", plist.display()))?;
    let section = format!("-Wl,-sectcreate,__TEXT,__entitlements,{}", plist.display());
    // The entitlements are part of the build: other ones make another tool.
    let source = format!("{SOURCE}\n/* entitlements:\n{ENTITLEMENTS}*/\n");
    sim_netshape::objc_tool(sdk, "displaytool", &source, &["-framework", "Foundation", &section])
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
    let (outer, inner) = device.builtin_displays().map_err(err)?;
    let Some(inner) = inner else {
        return Err(format!("folding needs an iPhone Duo (two built-in screens); {} is {}", info.name, info.label()));
    };
    let tool = tool(device)?;
    let flags = fold.args();
    let settings = settings(device, &tool, &info.runtime_id, &flags)?;
    let udid = info.udid.clone();
    if let Some(o) = fold.turn_first() {
        // A replay's settings carry no orientation: a sweep to where the hinge is carries it.
        turn(device, &tool, &info.runtime_id, &udid, duo::active(outer.lit(), inner.lit()), o)?;
    }
    let before = duo::active(outer.lit(), inner.lit());
    let poses = PoseLog::start(device);
    let started = Instant::now();
    let out = device.exec(&tool.display().to_string(), &[flags[0].clone(), settings], &[]).map_err(err);
    let swept = started.elapsed();
    let out = match out {
        Ok(out) => out,
        Err(e) => {
            poses.map(PoseLog::stop);
            return Err(e);
        }
    };
    if let Err(said) = duo::tool_finished(&out.stdout, &out.stderr) {
        poses.map(PoseLog::stop);
        return Err(format!("fold: {said}"));
    }
    // SpringBoard's pose lines say where the hinge stopped and which screen it left in use (the
    // angle alone doesn't between the ends: the swap boundary depends on the way it moved).
    let lines = poses.map(PoseLog::stop).unwrap_or_default();
    let logged = duo::logged_angle(lines.iter().map(String::as_str));
    let expected = duo::logged_screen(before, lines.iter().map(String::as_str)).or(duo::expected_screen(fold.target.angle));
    let screen = settle(&outer, &inner, before, expected);
    let angle = logged.unwrap_or(fold.target.angle);
    remember(&udid, angle);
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
    let info = device.info();
    let (outer, inner) = device.builtin_displays().map_err(err)?;
    let Some(inner) = inner else {
        return Err(format!("{} has one built-in screen; it turns with the orientation event", info.name));
    };
    let tool = tool(device)?;
    turn(device, &tool, &info.runtime_id, &info.udid, duo::active(outer.lit(), inner.lit()), orientation)
}

/// Sends SpringBoard `orientation` with a sweep to the angle the hinge was left at (the end the
/// screen in use, `shown`, says when simee hasn't folded the device).
fn turn(device: &Device, tool: &Path, runtime: &str, udid: &str, shown: Screen, orientation: Orientation) -> Result<(), String> {
    let angle = remembered(udid).unwrap_or(if shown == Screen::Inner { duo::OPEN } else { duo::CLOSED });
    let fold = duo::Fold::turn(angle, orientation);
    let flags = fold.args();
    let settings = settings(device, tool, runtime, &flags)?;
    let out = device.exec(&tool.display().to_string(), &[flags[0].clone(), settings], &[]).map_err(err)?;
    duo::tool_finished(&out.stdout, &out.stderr).map_err(|said| format!("rotate: {said}"))
}

/// The angle each device's hinge was last left at, by UDID (this process's folds).
static ANGLES: std::sync::Mutex<Option<std::collections::HashMap<String, f64>>> = std::sync::Mutex::new(None);

fn remember(udid: &str, angle: f64) {
    let mut angles = ANGLES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    angles.get_or_insert_with(Default::default).insert(udid.to_owned(), angle);
}

fn remembered(udid: &str) -> Option<f64> {
    ANGLES.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref()?.get(udid).copied()
}

/// SpringBoard's settings for the display tool's `flags` on `runtime` ([`duo::kept_settings`]):
/// kept beside the tool once its `parse` has run SpringBoard's own parser, which takes seconds to
/// load.
fn settings(device: &Device, tool: &Path, runtime: &str, flags: &[String]) -> Result<String, String> {
    let kept_path = tool.with_extension("settings");
    let kept = std::fs::read_to_string(&kept_path).unwrap_or_default();
    if let Some(hex) = duo::kept_settings(&kept, runtime, flags) {
        return Ok(hex);
    }
    let args: Vec<String> = std::iter::once("parse".to_string()).chain(flags.iter().cloned()).collect();
    let out = device.exec(&tool.display().to_string(), &args, &[]).map_err(err)?;
    let hex = duo::parsed_settings(&out.stdout, &out.stderr).map_err(|said| format!("fold: {said}"))?;
    // A cache: when it can't be written, the next fold parses again.
    let line = duo::settings_line(runtime, flags, &hex);
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&kept_path)
        .and_then(|mut f| std::io::Write::write_all(&mut f, line.as_bytes()));
    Ok(hex)
}

/// SpringBoard's hinge pose lines, streamed while the hinge moves ([`duo::POSE_LOG_PREDICATE`]).
struct PoseLog {
    pid: i32,
    lines: std::thread::JoinHandle<Vec<String>>,
}

impl PoseLog {
    /// Starts an in-device `log stream` and waits (up to [`LOG_READY`]) for its first line, so
    /// the sweep's lines aren't missed; `None` when it can't start.
    fn start(device: &Device) -> Option<Self> {
        let args = ["stream", "--style", "compact", "--predicate", duo::POSE_LOG_PREDICATE].map(str::to_owned);
        let (pid, reader) = device.exec_stream("log", &args, &[]).ok()?;
        let (ready, started) = mpsc::channel();
        let lines = std::thread::spawn(move || {
            let mut lines = Vec::new();
            for line in BufReader::new(reader).lines().map_while(Result::ok) {
                if lines.is_empty() {
                    let _ = ready.send(());
                }
                lines.push(line);
            }
            lines
        });
        let _ = started.recv_timeout(LOG_READY);
        Some(Self { pid, lines })
    }

    /// Stops the stream after [`LOG_TAIL`] and answers the lines it read.
    fn stop(self) -> Vec<String> {
        std::thread::sleep(LOG_TAIL);
        // The device's programs are host processes; the stream hasn't exited (its output is
        // open until it is signalled), so the pid is still its own.
        let _ = std::process::Command::new("/bin/kill").arg(self.pid.to_string()).status();
        self.lines.join().unwrap_or_default()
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

    use super::request;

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
