//! A running `host_app`'s screen for others (#6477): `record` makes a recording of the whole run, and `show_as` names the
//! run as a device, `host-app-<name>`, that `record_start` and `stream_start` take for as long as it runs.

use std::fs::File;
use std::time::Duration;

use serde_json::{Value, json};
use sim_core::platform::Platform;

use crate::params::opt_bool;

/// What a call asked for.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Asked {
    /// `record_start`'s `video` when the run is recorded: null when the call leaves it to [`usual_video`].
    record: Option<Value>,
    show_as: Option<String>,
}

impl Asked {
    pub(crate) fn parse(p: &Value) -> Result<Asked, String> {
        let record = match (opt_bool(p, "record")?.unwrap_or(false), &p["video"]) {
            (false, Value::Null) => None,
            (false, _) => return Err("`video` says how a run is recorded: it needs `record: true`".into()),
            (true, video) => {
                if !video.is_null() {
                    crate::record::check_video(video)?;
                }
                Some(video.clone())
            }
        };
        let show_as = match &p["show_as"] {
            Value::Null => None,
            Value::String(s) => Some(s.clone()),
            other => return Err(format!("`show_as` is a name, not {other}")),
        };
        Ok(Asked { record, show_as })
    }
}

/// How a run is recorded when the call doesn't say: 60 a second in the size its platform draws that often. Android's
/// pictures are drawn on a CPU, where a whole phone screen takes more than a frame's time, and the hardware encoder takes as long
/// for a whole iPhone's (docs/host-app.md).
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), allow(dead_code))]
fn usual_video(platform: Platform) -> Value {
    match platform {
        Platform::Android => json!({"fps": 60, "max_size": 1280, "bitrate": 6_000_000}),
        _ => json!({"fps": 60, "max_size": 1920, "bitrate": 8_000_000}),
    }
}

/// Runs the app with its frames in memory shared with this process, if the call asked for that, and adds to its answer
/// what became of them. `run` gets what the app's process has as its standard input.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn with_frames(
    asked: &Asked,
    platform: Platform,
    screen: (u32, u32),
    longest: Duration,
    run: &mut dyn FnMut(Option<&File>) -> Result<Value, String>,
) -> Result<Value, String> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    use sim_api_stream::runs;
    use sim_encode::run_frames::RunFrames;

    if *asked == Asked::default() {
        return run(None);
    }
    static RUN: AtomicU64 = AtomicU64::new(1);
    let name = asked.show_as.clone().unwrap_or_else(|| format!("{}-{}", std::process::id(), RUN.fetch_add(1, Ordering::Relaxed)));
    // A screen that turns has the same pixels, in longer rows.
    let side = screen.0.max(screen.1);
    let (frames, link) = RunFrames::new(side, screen.0.min(screen.1) + 64).map_err(|e| e.to_string())?;
    let frames = Arc::new(frames);
    let shown = runs::show(platform, &name, screen, frames.clone())?;
    let ended = AtomicBool::new(false);
    let link = File::from(std::os::fd::OwnedFd::from(link));
    let (answer, recording) = std::thread::scope(|s| {
        let recorder = asked.record.as_ref().map(|video| {
            let (frames, device, ended) = (&frames, shown.device(), &ended);
            let video = if video.is_null() { usual_video(platform) } else { video.clone() };
            s.spawn(move || {
                // From its first picture on: the start before it shows nothing.
                if !frames.first(&|| ended.load(Ordering::Relaxed)) {
                    return Err("the app drew no frame".to_owned());
                }
                let p = json!({"device": device, "video": video, "logs": false, "lease_s": 0, "max_duration_s": longest.as_secs() + 60});
                crate::record::call(&mut crate::session::Session::default(), "record_start", &p)
            })
        });
        let answer = run(Some(&link));
        ended.store(true, Ordering::Relaxed);
        // The frames end with the app's end of the socket; the last picture stands until the recording is stopped.
        drop(link);
        let recording = recorder.map(|r| {
            let started = r.join().unwrap_or_else(|_| Err("the recorder ended unexpectedly".into()))?;
            crate::record::call(&mut crate::session::Session::default(), "record_stop", &json!({"id": started["id"]}))
                .map(|m| json!({"id": started["id"], "dir": started["dir"], "fps": started["fps"], "duration_s": m["span"]["t1_ns"].as_u64().map(|ns| ns as f64 / 1e9)}))
        });
        (answer, recording)
    });
    let mut answer = answer?;
    let counts = frames.counts();
    answer["frames"] = json!({"device": shown.device(), "drawn": counts.frames, "dropped": counts.dropped, "skipped": counts.skipped, "cpu_copies": counts.copies});
    if let Some(recording) = recording {
        answer["recording"] = recording.unwrap_or_else(|why: String| json!({"error": why}));
    }
    Ok(answer)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn with_frames(
    asked: &Asked,
    _: Platform,
    _: (u32, u32),
    _: Duration,
    run: &mut dyn FnMut(Option<&File>) -> Result<Value, String>,
) -> Result<Value, String> {
    if *asked == Asked::default() { run(None) } else { Err("`record` and `show_as` work on macOS and Linux".into()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_says_what_its_frames_are_for() {
        assert_eq!(Asked::parse(&json!({"record": false})), Ok(Asked::default()));
        let all = Asked::parse(&json!({"record": true, "show_as": "mine"})).expect("asked");
        assert_eq!((all.record, all.show_as.as_deref()), (Some(Value::Null), Some("mine")));
        assert_eq!(Asked::parse(&json!({"record": true, "video": {"fps": 30}})).expect("asked").record, Some(json!({"fps": 30})));
        for platform in [Platform::Android, Platform::Ios] {
            assert_eq!(crate::record::check_video(&usual_video(platform)), Ok(()));
        }
        assert!(Asked::parse(&json!({"record": true, "video": {"speed": 30}})).expect_err("no such thing").contains("speed"));
        assert!(Asked::parse(&json!({"video": {"fps": 30}})).expect_err("recorded or not").contains("record: true"));
        assert!(Asked::parse(&json!({"record": "yes"})).is_err());
        assert!(Asked::parse(&json!({"show_as": 1})).is_err());
    }

    #[test]
    #[cfg(unix)]
    fn a_run_nobody_wants_to_see_shares_nothing() {
        let mut had = true;
        let out = with_frames(&Asked::default(), Platform::Ios, (64, 64), Duration::from_secs(1), &mut |f| {
            had = f.is_some();
            Ok(json!({}))
        });
        assert_eq!((out, had), (Ok(json!({})), false));
    }
}
