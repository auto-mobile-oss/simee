//! `audio_wait` (#2951): waits for a device to start or stop making sound, or to play a tone.
//!
//! It reads the same tap a recording's audio track does (`record::audio::host_sources`: an iOS
//! device's process tap in stream mode, an Android device's emu tee), a buffer at a time on a
//! thread of its own, into `sim_core::vad`'s detector: RMS over 20 ms windows with hysteresis and
//! a hold time, or Goertzel for one frequency. It answers when the wait is met or at the timeout,
//! with how long it waited, when the state that met it began (from the call's start, on the
//! tap's clock) and the levels it heard.
//!
//! Time. Buffers are placed by their stamps where those are on this process's clock; for an
//! Android device on Windows they are emu's own process clock, so they are placed by arrival
//! (`Stamps::Arrival`). The answer comes at the timeout plus the teardown: the source's stop
//! (up to 2 s for an iOS helper) and [`JOIN_GRACE`] for its reader, so a call may take about 3 s
//! longer than `timeout_ms`; `waited_ms` is measured before it.
//!
//! An iOS tap rebuild (the device's audio clients changed) is unknown time, not silence: the
//! helper marks where it began (`sim_audio::stream::Item::RebuildBegan`, #3144), which stops the
//! detector's idle accounting until the rebuilt tap's first buffer. The old tap runs until then
//! (#4103) without the new clients' audio, so what it hears can be a sound or a tone but not
//! silence. A status the tap sends (dropped audio, a tap that can't be rebuilt, silence that looks
//! like a missing permission) is the answer's `warning`.

use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_audio::stream::{Item, Status};
use sim_core::platform::Platform;
use sim_core::vad::{Config, Detector, Until, arrival_start_ns};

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
const JOIN_GRACE: Duration = Duration::from_millis(500);

/// Whose clock a source's buffer stamps are on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stamps {
    /// This process's `sim_hostclock::mono_ns`: place buffers by them.
    Host,
    /// Another process's clock (emu's on Windows, where `mono_ns` counts from the process's first
    /// call): place buffers by when they arrive.
    Arrival,
}

impl Stamps {
    /// The stamps of `platform`'s source on this host.
    pub fn of(platform: Platform) -> Stamps {
        if cfg!(windows) && platform == Platform::Android { Stamps::Arrival } else { Stamps::Host }
    }
}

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
    let mut out = run(source, request, sim_hostclock::mono_ns, Stamps::of(platform))?;
    out["device"] = json!(id);
    out["platform"] = json!(platform);
    Ok(out)
}

/// Reads `source` into the detector until the wait is met or `request.timeout` passes; `clock`
/// is this process's clock and `stamps` says whether the source's stamps are on it.
pub fn run(source: AudioSource, request: Request, clock: fn() -> u64, stamps: Stamps) -> Result<Value, String> {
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
    // The tap doesn't cover every client of the device now.
    let mut partial = false;
    let mut warning = None;
    // A suspected missing permission, until a sample other than zero proves it wrong.
    let mut silent = None;
    while detector.matched().is_none() {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        match rx.recv_timeout(POLL.min(deadline - now)) {
            Ok(Ok(Some(Item::RebuildBegan { t_mono_ns }))) => {
                let t = match stamps {
                    Stamps::Host => t_mono_ns,
                    Stamps::Arrival => clock(),
                };
                detector.rebuild_began(t);
                partial = true;
            }
            Ok(Ok(Some(Item::Status { status, .. }))) => {
                let message = Some(status.message(crate::audio_permission::app().as_deref()));
                if matches!(status, Status::SilentWhilePlaying { .. }) { silent = message } else { warning = message }
            }
            // `feed` would resume the idle accounting: this buffer doesn't end the unknown time.
            Ok(Ok(Some(Item::Buffer(b)))) if partial && !b.discontinuity && request.config.until == Until::Silence => {}
            Ok(Ok(Some(Item::Buffer(b)))) => {
                if silent.is_some() && b.pcm.iter().any(|&v| v != 0) {
                    silent = None;
                }
                if let Err(e) = detector.check_rate(b.sample_rate) {
                    failed = Some(e);
                    break;
                }
                let channels = sim_audio::stream::CHANNELS;
                let t = match stamps {
                    Stamps::Host => b.t_mono_ns,
                    Stamps::Arrival => arrival_start_ns(clock(), b.pcm.len() / channels, b.sample_rate, detector.cursor_ns()),
                };
                if b.discontinuity {
                    partial = false;
                    detector.rebuilt(t);
                }
                detector.feed(t, b.sample_rate, channels, &b.pcm);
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
        "warning": warning.or(silent),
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
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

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
                    return Ok(Some(Buffer { t_mono_ns: due, sample_rate: 48_000, pcm, discontinuity: false }.into()));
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
        assert!(err(json!({"until": "tone", "tone_hz": 30})).contains("at least 50 Hz"));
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
        let out = run(source, request(json!({"until": "sound", "timeout_ms": 5000})), sim_hostclock::mono_ns, Stamps::Host).expect("run");
        assert_eq!(out["matched"], true, "{out}");
        assert_eq!(out["until"], "sound");
        assert!(out["waited_ms"].as_u64().expect("waited") < 4000, "{out}");
        assert!(out["at_ms"].as_u64().is_some());
        assert!((out["peak"].as_f64().expect("peak") - 0.5).abs() < 0.01, "{out}");
        assert!(out["rms_dbfs"].as_f64().expect("rms") > -10.0, "{out}");
        assert!(stopped.load(Ordering::Acquire), "the source was stopped");
    }

    #[test]
    fn a_quiet_source_times_out_a_sound_wait_and_meets_a_silence_wait() {
        let (source, stopped) = playing(Vec::new(), 0);
        let out = run(source, request(json!({"until": "sound", "timeout_ms": 300})), sim_hostclock::mono_ns, Stamps::Host).expect("run");
        assert_eq!(out["matched"], false, "{out}");
        assert!(out["waited_ms"].as_u64().expect("waited") >= 300, "{out}");
        assert_eq!(out["at_ms"], Value::Null);
        assert_eq!(out["peak_hz"], Value::Null);
        assert!(stopped.load(Ordering::Acquire));
        // No buffers at all: silence, counted once older than the tap's slack.
        let (source, _) = playing(Vec::new(), 0);
        let out =
            run(source, request(json!({"until": "silence", "min_ms": 100, "timeout_ms": 5000})), sim_hostclock::mono_ns, Stamps::Host)
                .expect("run");
        assert_eq!(out["matched"], true, "{out}");
        assert_eq!(out["at_ms"], 0);
        let waited = out["waited_ms"].as_u64().expect("waited");
        // Met when the startup grace (1 s) ends; the upper bound is wide
        // because the waits are real sleeps and a loaded CI runner stretches them.
        assert!((990..6000).contains(&waited), "the grace: {out}");
    }

    #[test]
    fn a_tone_that_stops_meets_a_silence_wait_after_it() {
        // 300 ms of tone, then the source sends nothing (a guest mixer gone to standby).
        let (source, _) = playing(tone_s16(440.0, 48_000, 2, 0.3, 0.5), 30);
        let out =
            run(source, request(json!({"until": "silence", "min_ms": 200, "timeout_ms": 5000})), sim_hostclock::mono_ns, Stamps::Host)
                .expect("run");
        assert_eq!(out["matched"], true, "{out}");
        assert!(out["at_ms"].as_u64().expect("at") >= 250, "after the tone: {out}");
        let hz = out["peak_hz"].as_f64().expect("the tone was heard");
        assert!((hz - 440.0).abs() < 10.0, "{out}");
    }

    #[test]
    fn stamps_on_another_clock_are_placed_by_arrival() {
        // A tone whose stamps run an hour ahead (another process's clock): placed by those, the
        // hour before the first buffer would be quiet and a silence wait would match at once.
        let (source, _) = playing(tone_s16(440.0, 48_000, 2, 3.0, 0.5), usize::MAX);
        let mut inner = source.next;
        let skewed = AudioSource {
            next: Box::new(move || {
                let mut b = inner();
                if let Ok(Some(Item::Buffer(buf))) = b.as_mut() {
                    buf.t_mono_ns += 3_600_000_000_000;
                }
                b
            }),
            stop: source.stop,
        };
        let req = request(json!({"until": "silence", "min_ms": 200, "timeout_ms": 1500}));
        let out = run(skewed, req, sim_hostclock::mono_ns, Stamps::Arrival).expect("run");
        assert_eq!(out["matched"], false, "the tone is playing: {out}");
        assert!(out["rms_dbfs"].as_f64().expect("rms") > -20.0, "{out}");
        assert_eq!(Stamps::of(Platform::Ios), Stamps::Host);
        assert_eq!(Stamps::of(Platform::Android) == Stamps::Arrival, cfg!(windows));
    }

    /// [`a_marked_rebuild_is_not_silence`]'s virtual clock, in ns: the source moves it to each
    /// item's due time, and only once `run` has read it since the item before, so `run` never
    /// reads a time past audio it hasn't been handed yet by more than one item.
    static VIRTUAL_NS: AtomicU64 = AtomicU64::new(1_000_000_000);
    /// How many times `run` has read [`VIRTUAL_NS`].
    static VIRTUAL_READS: AtomicU64 = AtomicU64::new(0);

    fn virtual_clock() -> u64 {
        VIRTUAL_READS.fetch_add(1, Ordering::AcqRel);
        VIRTUAL_NS.load(Ordering::Acquire)
    }

    /// #3144: a tap rebuild of 1 s, marked as it begins, while a tone plays on either side: a
    /// silence wait isn't met in the gap, only once the rebuilt tap's tone ends. Paced on
    /// [`virtual_clock`] (#3373), so the 2.8 s it covers take a fraction of that.
    #[test]
    fn a_marked_rebuild_is_not_silence() {
        let stopped = Arc::new(AtomicBool::new(false));
        let tone = tone_s16(440.0, 48_000, 2, 1.0, 0.5);
        // (due ms after the first call, the item at that time on the clock)
        let mut script: Vec<(u64, Option<Vec<i16>>, bool)> = Vec::new();
        for (i, pcm) in tone.chunks(960).take(30).enumerate() {
            script.push((i as u64 * 10, Some(pcm.to_vec()), false));
        }
        script.push((300, None, false));
        for (i, pcm) in tone.chunks(960).take(100).enumerate() {
            script.push((1_300 + i as u64 * 10, Some(pcm.to_vec()), i == 0));
        }
        script.reverse();
        let t0 = VIRTUAL_NS.load(Ordering::Acquire);
        // `run`'s reads when the last item was handed over: the next waits for one more.
        let mut handed = None;
        let flag = stopped.clone();
        let next = move || {
            loop {
                if flag.load(Ordering::Acquire) {
                    return Ok(None);
                }
                if handed.is_some_and(|r| VIRTUAL_READS.load(Ordering::Acquire) <= r) {
                    std::thread::sleep(Duration::from_micros(200));
                    continue;
                }
                let Some((due, pcm, rebuilt)) = script.pop() else {
                    // The script is done: time runs on (10 ms a step) for the silence to show.
                    VIRTUAL_NS.fetch_add(10_000_000, Ordering::AcqRel);
                    std::thread::sleep(Duration::from_millis(1));
                    continue;
                };
                let t = t0 + due * 1_000_000;
                VIRTUAL_NS.fetch_max(t, Ordering::AcqRel);
                handed = Some(VIRTUAL_READS.load(Ordering::Acquire));
                return Ok(Some(match pcm {
                    Some(pcm) => Item::Buffer(Buffer { t_mono_ns: t, sample_rate: 48_000, pcm, discontinuity: rebuilt }),
                    None => Item::RebuildBegan { t_mono_ns: t },
                }));
            }
        };
        let flag = stopped.clone();
        let source = AudioSource { next: Box::new(next), stop: Box::new(move || flag.store(true, Ordering::Release)) };
        let req = request(json!({"until": "silence", "min_ms": 500, "timeout_ms": 8000}));
        let out = run(source, req, virtual_clock, Stamps::Host).expect("run");
        assert_eq!(out["matched"], true, "quiet after the rebuilt tap's tone: {out}");
        // The tone after the rebuild ends 2.3 s in; the gap at 0.3-1.3 s is not the silence.
        assert!(out["at_ms"].as_u64().expect("at") >= 2_200, "{out}");
        assert!(stopped.load(Ordering::Acquire));
    }

    /// #4103: while a rebuild is pending the old tap still sends buffers, without the new clients'
    /// audio: quiet ones aren't the device's silence, a tone in one is a sound, and what the tap says
    /// went wrong is the answer's warning.
    #[test]
    fn a_tap_that_covers_part_of_the_device_proves_sound_but_not_silence() {
        let partial = |level: i16| {
            let stopped = Arc::new(AtomicBool::new(false));
            let (flag, mut n) = (stopped.clone(), 0u64);
            let mut t0 = None;
            let next = move || {
                let t0 = *t0.get_or_insert_with(sim_hostclock::mono_ns);
                n += 1;
                match n {
                    1 => return Ok(Some(Item::RebuildBegan { t_mono_ns: t0 })),
                    2 => return Ok(Some(Item::Status { t_mono_ns: t0, status: Status::Degraded { failures: 6 } })),
                    _ => {}
                }
                let due = t0 + (n - 3) * 10_000_000;
                while sim_hostclock::mono_ns() < due {
                    std::thread::sleep(Duration::from_millis(1));
                }
                if flag.load(Ordering::Acquire) {
                    return Ok(None);
                }
                Ok(Some(Buffer { t_mono_ns: due, sample_rate: 48_000, pcm: vec![level; 960], discontinuity: false }.into()))
            };
            AudioSource { next: Box::new(next), stop: Box::new(move || stopped.store(true, Ordering::Release)) }
        };
        let req = request(json!({"until": "silence", "min_ms": 200, "timeout_ms": 2000}));
        let out = run(partial(0), req, sim_hostclock::mono_ns, Stamps::Host).expect("run");
        assert_eq!(out["matched"], false, "{out}");
        assert!(out["warning"].as_str().is_some_and(|w| w.contains("couldn't be rebuilt")), "{out}");
        let req = request(json!({"until": "sound", "timeout_ms": 5000}));
        let out = run(partial(10_000), req, sim_hostclock::mono_ns, Stamps::Host).expect("run");
        assert_eq!(out["matched"], true, "{out}");
    }

    /// #4103: digital silence from a playing device suggests a missing permission, until a sound
    /// proves the permission is there.
    #[test]
    fn a_sound_withdraws_the_permission_warning() {
        let suspected = |level: i16| {
            let mut n = 0u64;
            let mut t0 = None;
            let next = move || {
                let t0 = *t0.get_or_insert_with(sim_hostclock::mono_ns);
                n += 1;
                if n == 1 {
                    return Ok(Some(Item::Status { t_mono_ns: t0, status: Status::SilentWhilePlaying { ms: 1000 } }));
                }
                let due = t0 + (n - 2) * 10_000_000;
                while sim_hostclock::mono_ns() < due {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Ok(Some(Buffer { t_mono_ns: due, sample_rate: 48_000, pcm: vec![level; 960], discontinuity: false }.into()))
            };
            AudioSource { next: Box::new(next), stop: Box::new(|| {}) }
        };
        let req = request(json!({"until": "sound", "timeout_ms": 5000}));
        let out = run(suspected(10_000), req, sim_hostclock::mono_ns, Stamps::Host).expect("run");
        assert_eq!((&out["matched"], &out["warning"]), (&json!(true), &Value::Null), "{out}");
        let req = request(json!({"until": "sound", "timeout_ms": 300}));
        let out = run(suspected(0), req, sim_hostclock::mono_ns, Stamps::Host).expect("run");
        assert!(out["warning"].as_str().is_some_and(|w| w.contains("System Audio Recording")), "{out}");
    }

    #[test]
    fn a_tone_over_half_the_rate_is_an_error() {
        let (source, _) = playing(tone_s16(1000.0, 48_000, 2, 1.0, 0.5), usize::MAX);
        let req = request(json!({"until": "tone", "tone_hz": 30000, "timeout_ms": 2000}));
        let err = run(source, req, sim_hostclock::mono_ns, Stamps::Host).expect_err("refused");
        assert!(err.contains("half"), "{err}");
    }

    #[test]
    fn a_failing_source_is_an_error() {
        let source = AudioSource { next: Box::new(|| Err("audio tee: gone".into())), stop: Box::new(|| {}) };
        let err =
            run(source, request(json!({"until": "sound", "timeout_ms": 1000})), sim_hostclock::mono_ns, Stamps::Host).expect_err("error");
        assert_eq!(err, "audio tee: gone");
        let source = AudioSource { next: Box::new(|| Ok(None)), stop: Box::new(|| {}) };
        let err =
            run(source, request(json!({"until": "sound", "timeout_ms": 1000})), sim_hostclock::mono_ns, Stamps::Host).expect_err("ended");
        assert!(err.contains("ended before"), "{err}");
    }
}
