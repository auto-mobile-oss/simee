//! `audio_wait` (#2951): waits for a device to start or stop making sound, or to play a tone.
//!
//! It reads the same tap a recording's audio track does (`record::audio::host_sources`: an iOS
//! device's process tap in stream mode, an Android device's emu tee), a buffer at a time on a
//! thread of its own, into `sim_core::vad`'s detector: RMS over 20 ms windows with hysteresis and
//! a hold time, or Goertzel for one frequency. It answers when the wait is met or at the timeout,
//! with how long it waited, when the state that met it began (from the call's start, on the
//! tap's clock) and the levels it heard.

use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::platform::Platform;
use sim_core::vad::{Config, Detector, Until};

use crate::methods::Session;
use crate::params::{opt_u64, str_param};
use crate::record::audio::AudioSource;

pub const METHODS: &[&str] = &["audio_wait"];

/// `timeout_ms` when the call gives none.
pub const DEFAULT_TIMEOUT_MS: u64 = 10_000;
/// The longest wait one call makes: 10 minutes.
pub const MAX_TIMEOUT_MS: u64 = 600_000;
/// How often the wait looks at the clock while no buffer comes (the idle time is silence).
const POLL: Duration = Duration::from_millis(20);
/// How long a stopping source has to end its reader.
const JOIN_GRACE: Duration = Duration::from_secs(3);

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// What the call asks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Request {
    pub config: Config,
    pub timeout: Duration,
}

impl Request {
    /// `until` (sound, silence or tone with `tone_hz`), `min_ms`, `threshold_dbfs`, `timeout_ms`.
    pub fn parse(p: &Value) -> Result<Request, String> {
        let until = str_param(p, "until").ok_or("missing string parameter `until` (sound, silence or tone)")?;
        let tone_hz = number(p, "tone_hz")?;
        let mut config = Config::new(Until::parse(until, tone_hz)?);
        if let Some(t) = number(p, "threshold_dbfs")? {
            if !(-160.0..=0.0).contains(&t) {
                return Err(format!("threshold_dbfs must be from -160 to 0 (dB below full scale), not {t}"));
            }
            config.threshold_dbfs = t;
        }
        if let Some(v) = p.get("min_ms").filter(|v| !v.is_null()) {
            config.min_ms = v.as_u64().ok_or_else(|| format!("min_ms must be a whole number of ms, not {v}"))?;
        }
        let timeout_ms = match p.get("timeout_ms").filter(|v| !v.is_null()) {
            None => DEFAULT_TIMEOUT_MS,
            Some(v) => opt_u64(p, "timeout_ms").ok_or_else(|| format!("timeout_ms must be a whole number of ms, not {v}"))?,
        };
        if timeout_ms == 0 || timeout_ms > MAX_TIMEOUT_MS {
            return Err(format!("timeout_ms must be from 1 to {MAX_TIMEOUT_MS}, not {timeout_ms}"));
        }
        if config.min_ms >= timeout_ms {
            return Err(format!("min_ms ({}) must be shorter than timeout_ms ({timeout_ms}): the wait could never be met", config.min_ms));
        }
        Ok(Request { config, timeout: Duration::from_millis(timeout_ms) })
    }
}

/// An optional number: absent or null is `None`, any other type is refused.
fn number(p: &Value, key: &str) -> Result<Option<f64>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_f64().map(Some).ok_or_else(|| format!("{key} must be a number, not {v}")),
    }
}

pub fn call(s: &mut Session, p: &Value) -> Result<Value, String> {
    let (platform, id) = crate::methods::resolve(s, p)?;
    let id = if platform == Platform::Ios {
        // `resolve` hands an iOS query back as written: `booted` and names are the iOS backend's to
        // select, in the call's set; a UDID is checked there too, so one the set lacks is refused.
        crate::methods::pick_simulator(&crate::ios::selection_infos(&mut s.ios)?, str_param(p, "device").unwrap_or("booted"))?
    } else {
        id
    };
    let request = Request::parse(p)?;
    let source = crate::record::audio::host_sources(&id, platform).map_err(|e| format!("audio: {e}"))?;
    let mut out = run(source, request, sim_hostclock::mono_ns)?;
    out["device"] = json!(id);
    out["platform"] = json!(platform);
    Ok(out)
}

/// Reads `source` into the detector until the wait is met or `request.timeout` passes; `clock`
/// is the clock the source stamps its buffers on.
pub fn run(source: AudioSource, request: Request, clock: fn() -> u64) -> Result<Value, String> {
    let AudioSource { mut next, stop } = source;
    let (tx, rx) = mpsc::channel();
    let reader = std::thread::Builder::new()
        .name("simee-audio-wait".into())
        .spawn(move || {
            loop {
                let item = next();
                let end = !matches!(item, Ok(Some(_)));
                if tx.send(item).is_err() || end {
                    break;
                }
            }
        })
        .map_err(|e| format!("audio thread: {e}"))?;
    let started = Instant::now();
    let deadline = started + request.timeout;
    let mut detector = Detector::new(request.config, clock());
    let mut failed = None;
    while detector.matched().is_none() {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        match rx.recv_timeout(POLL.min(deadline - now)) {
            Ok(Ok(Some(b))) => {
                detector.feed(b.t_mono_ns, b.sample_rate, sim_audio::stream::CHANNELS, &b.pcm);
            }
            Ok(Ok(None)) | Err(RecvTimeoutError::Disconnected) => {
                failed = Some("the device's audio tap ended before the wait was met".to_owned());
                break;
            }
            Ok(Err(e)) => {
                failed = Some(e);
                break;
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        detector.idle_until(clock());
    }
    let waited = started.elapsed();
    stop();
    // The stop ends the source's `next`; a reader that outlives the grace is left to end alone.
    let join_by = Instant::now() + JOIN_GRACE;
    while !reader.is_finished() && Instant::now() < join_by {
        std::thread::sleep(Duration::from_millis(10));
    }
    if reader.is_finished() {
        let _ = reader.join();
    }
    if let (Some(e), None) = (failed, detector.matched()) {
        return Err(e);
    }
    let m = detector.matched();
    let level = detector.level();
    let until = match request.config.until {
        Until::Sound => "sound",
        Until::Silence => "silence",
        Until::Tone(_) => "tone",
    };
    Ok(json!({
        "matched": m.is_some(),
        "until": until,
        "waited_ms": u64::try_from(waited.as_millis()).unwrap_or(u64::MAX),
        "at_ms": m.map(|m| m.at_ms),
        "duration_ms": m.map(|m| m.duration_ms),
        "rms_dbfs": round2(level.rms_dbfs),
        "loudest_dbfs": round2(level.loudest_dbfs),
        "peak": round4(level.peak),
        "peak_dbfs": round2(level.peak_dbfs),
        "peak_hz": level.peak_hz.map(|hz| (hz * 10.0).round() / 10.0),
        "threshold_dbfs": request.config.threshold_dbfs,
        "min_ms": request.config.min_ms,
    }))
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use sim_audio::stream::Buffer;
    use sim_core::wav::tone_s16;

    use super::*;

    fn request(p: Value) -> Request {
        Request::parse(&p).expect("request")
    }

    /// A source that plays `pcm` in 10 ms buffers stamped on the host clock as it goes (at most
    /// `limit` of them), then sends nothing until stopped; `stopped` says whether the stop came.
    fn playing(pcm: Vec<i16>, limit: usize) -> (AudioSource, Arc<AtomicBool>) {
        let stopped = Arc::new(AtomicBool::new(false));
        let mut chunks: Vec<Vec<i16>> = pcm.chunks(960).map(<[i16]>::to_vec).collect();
        chunks.truncate(limit);
        chunks.reverse();
        let mut t0 = None;
        let mut sent = 0u64;
        let flag = stopped.clone();
        // Paced as a tap is: buffer n is stamped and sent n x 10 ms after the first.
        let next = move || {
            let t0 = *t0.get_or_insert_with(sim_hostclock::mono_ns);
            loop {
                if flag.load(Ordering::Acquire) {
                    return Ok(None);
                }
                let due = t0 + sent * 10_000_000;
                if let Some(pcm) = chunks.pop_if(|_| sim_hostclock::mono_ns() >= due) {
                    sent += 1;
                    return Ok(Some(Buffer { t_mono_ns: due, sample_rate: 48_000, pcm, discontinuity: false }));
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        let flag = stopped.clone();
        (AudioSource { next: Box::new(next), stop: Box::new(move || flag.store(true, Ordering::Release)) }, stopped)
    }

    #[test]
    fn the_request_parses_with_defaults_and_refuses_what_cant_work() {
        let r = request(json!({"until": "silence"}));
        assert_eq!((r.config.min_ms, r.config.threshold_dbfs, r.timeout), (500, -50.0, Duration::from_secs(10)));
        let r = request(json!({"until": "tone", "tone_hz": 1000, "threshold_dbfs": -30, "min_ms": 100, "timeout_ms": 2000}));
        assert_eq!(r.config.until, Until::Tone(1000.0));
        assert_eq!((r.config.min_ms, r.config.threshold_dbfs, r.timeout), (100, -30.0, Duration::from_secs(2)));
        let err = |p: Value| Request::parse(&p).expect_err("refused");
        assert!(err(json!({})).contains("until"));
        assert!(err(json!({"until": "tone"})).contains("tone_hz"));
        assert!(err(json!({"until": "sound", "threshold_dbfs": 3})).contains("-160 to 0"));
        assert!(err(json!({"until": "sound", "threshold_dbfs": "loud"})).contains("must be a number"));
        assert!(err(json!({"until": "sound", "timeout_ms": 0})).contains("from 1"));
        assert!(err(json!({"until": "sound", "timeout_ms": 600_001})).contains("600000"));
        assert!(err(json!({"until": "sound", "timeout_ms": 1.5})).contains("whole number"));
        assert!(err(json!({"until": "silence", "timeout_ms": 400})).contains("never be met"), "the default 500 ms hold");
        assert!(err(json!({"until": "sound", "min_ms": -1})).contains("whole number"));
    }

    #[test]
    fn a_tone_meets_a_sound_wait_and_says_what_it_heard() {
        let (source, stopped) = playing(tone_s16(1000.0, 48_000, 2, 1.0, 0.5), usize::MAX);
        let out = run(source, request(json!({"until": "sound", "timeout_ms": 5000})), sim_hostclock::mono_ns).expect("run");
        assert_eq!(out["matched"], true, "{out}");
        assert_eq!(out["until"], "sound");
        assert!(out["waited_ms"].as_u64().expect("waited") < 2000, "{out}");
        assert!(out["at_ms"].as_u64().is_some());
        assert!((out["peak"].as_f64().expect("peak") - 0.5).abs() < 0.01, "{out}");
        assert!(out["rms_dbfs"].as_f64().expect("rms") > -10.0, "{out}");
        assert!(stopped.load(Ordering::Acquire), "the source was stopped");
    }

    #[test]
    fn a_quiet_source_times_out_a_sound_wait_and_meets_a_silence_wait() {
        let (source, stopped) = playing(Vec::new(), 0);
        let out = run(source, request(json!({"until": "sound", "timeout_ms": 300})), sim_hostclock::mono_ns).expect("run");
        assert_eq!(out["matched"], false, "{out}");
        assert!(out["waited_ms"].as_u64().expect("waited") >= 300, "{out}");
        assert_eq!(out["at_ms"], Value::Null);
        assert_eq!(out["peak_hz"], Value::Null);
        assert!(stopped.load(Ordering::Acquire));
        // No buffers at all: silence, counted once older than the tap's slack.
        let (source, _) = playing(Vec::new(), 0);
        let out =
            run(source, request(json!({"until": "silence", "min_ms": 100, "timeout_ms": 3000})), sim_hostclock::mono_ns).expect("run");
        assert_eq!(out["matched"], true, "{out}");
        assert_eq!(out["at_ms"], 0);
        let waited = out["waited_ms"].as_u64().expect("waited");
        assert!((290..1500).contains(&waited), "the slack plus the hold: {out}");
    }

    #[test]
    fn a_tone_that_stops_meets_a_silence_wait_after_it() {
        // 300 ms of tone, then the source sends nothing (a guest mixer gone to standby).
        let (source, _) = playing(tone_s16(440.0, 48_000, 2, 0.3, 0.5), 30);
        let out =
            run(source, request(json!({"until": "silence", "min_ms": 200, "timeout_ms": 5000})), sim_hostclock::mono_ns).expect("run");
        assert_eq!(out["matched"], true, "{out}");
        assert!(out["at_ms"].as_u64().expect("at") >= 250, "after the tone: {out}");
        let hz = out["peak_hz"].as_f64().expect("the tone was heard");
        assert!((hz - 440.0).abs() < 10.0, "{out}");
    }

    #[test]
    fn a_failing_source_is_an_error() {
        let source = AudioSource { next: Box::new(|| Err("audio tee: gone".into())), stop: Box::new(|| {}) };
        let err = run(source, request(json!({"until": "sound", "timeout_ms": 1000})), sim_hostclock::mono_ns).expect_err("error");
        assert_eq!(err, "audio tee: gone");
        let source = AudioSource { next: Box::new(|| Ok(None)), stop: Box::new(|| {}) };
        let err = run(source, request(json!({"until": "sound", "timeout_ms": 1000})), sim_hostclock::mono_ns).expect_err("ended");
        assert!(err.contains("ended before"), "{err}");
    }
}
