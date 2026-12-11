//! `vad`: an energy-based sound activity detector over a device's audio, for `audio_wait` (#2951).
//!
//! A [`Detector`] is fed a tap's buffers (interleaved s16, each with the host time of its first
//! frame) and cuts them into windows of [`Config::window_ms`]. Each window has a level: its RMS
//! in dBFS for `sound` and `silence`, or for `tone` the RMS of the one frequency asked for
//! (Goertzel) when that frequency carries at least [`TONE_SHARE`] of the window's energy. The
//! state turns active when a window's level reaches [`Config::threshold_dbfs`], and back only when
//! one falls [`Config::hysteresis_db`] below it, so a level that hovers at the threshold doesn't
//! flap. The wait is met once the asked-for state (active for `sound` and `tone`, quiet for
//! `silence`) has held for [`Config::min_ms`]: the hold time.
//!
//! A tap sends nothing while the device plays nothing (an iOS process tap before the first audio
//! client, an Android guest whose mixer went to standby), so time with no buffers is silence:
//! [`Detector::idle_until`] counts it once it is more than [`IDLE_SLACK_NS`] old, and a buffer
//! that starts past where the last ended counts the hole before it the same way. A tap that has not
//! delivered yet is not known to be quiet (the iOS helper takes a while to start, and again after
//! a rebuild): idle time counts only once a buffer has arrived, or [`STARTUP_GRACE_NS`] has passed
//! for a device that sends nothing at all, and the time before the first buffer never counts toward
//! a hold. A rebuild is unknown time, not quiet: the iOS helper marks where it began
//! ([`Detector::rebuild_began`], #3144), which stops idle accounting until the next buffer, and
//! [`Detector::rebuilt`] (that buffer's discontinuity) skips the gap and restarts the hold after
//! it. [`arrival_start_ns`] places buffers by arrival for hosts whose stamps are on another
//! process's clock.

/// The share of a window's energy (its channels averaged) a tone must carry to count as present.
pub const TONE_SHARE: f64 = 0.4;

/// How far behind the host clock a tap's buffers may arrive before the time with none is silence.
pub const IDLE_SLACK_NS: u64 = 200_000_000;

/// How long a tap may send nothing before a device that plays nothing counts as quiet from the
/// start: an iOS tap's helper needs well under this to deliver its first buffer.
pub const STARTUP_GRACE_NS: u64 = 1_000_000_000;

/// The lowest `tone_hz` measured: one cycle in a 20 ms window.
pub const MIN_TONE_HZ: f64 = 50.0;

/// The floor of every level: the iOS helper's and `wav::Stats::dbfs`'s for silence.
pub const FLOOR_DBFS: f64 = -160.0;

/// The most recent active samples (mono) kept to name the strongest tone heard.
const TAIL: usize = 1 << 14;

/// What the wait is for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Until {
    /// Any sound at or above the threshold.
    Sound,
    /// Quiet (below the threshold less the hysteresis) for the hold time.
    Silence,
    /// A tone at this frequency, in Hz, at or above the threshold.
    Tone(f64),
}

impl Until {
    /// `until` as the API names it, with `tone_hz` for `tone`.
    pub fn parse(until: &str, tone_hz: Option<f64>) -> Result<Until, String> {
        match (until, tone_hz) {
            ("sound", _) => Ok(Until::Sound),
            ("silence", _) => Ok(Until::Silence),
            ("tone", Some(hz)) if hz.is_finite() && hz >= MIN_TONE_HZ => Ok(Until::Tone(hz)),
            ("tone", Some(hz)) if hz.is_finite() && hz > 0.0 => {
                Err(format!("tone_hz must be at least {MIN_TONE_HZ} Hz (one cycle in a 20 ms window), not {hz}"))
            }
            ("tone", Some(hz)) => Err(format!("tone_hz must be a positive frequency in Hz, not {hz}")),
            ("tone", None) => Err("until `tone` needs tone_hz, the tone's frequency in Hz".into()),
            (other, _) => Err(format!("until must be sound, silence or tone, not `{other}`")),
        }
    }
}

/// How the detector decides.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Config {
    pub until: Until,
    /// The level a window must reach to count as sound (or as the tone).
    pub threshold_dbfs: f64,
    /// How far below the threshold a window must fall to count as quiet again.
    pub hysteresis_db: f64,
    /// How long the asked-for state must hold, in ms (0: the first window that has it).
    pub min_ms: u64,
    /// The length of one window, in ms.
    pub window_ms: u32,
}

impl Config {
    /// The defaults for `until`: -50 dBFS, 6 dB of hysteresis, 20 ms windows; held for one window
    /// for sound and a tone, and 500 ms for silence.
    pub fn new(until: Until) -> Config {
        Config { until, threshold_dbfs: -50.0, hysteresis_db: 6.0, min_ms: if until == Until::Silence { 500 } else { 0 }, window_ms: 20 }
    }
}

/// When the wait was met, in ms from the detector's origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Match {
    /// When the state that met it began.
    pub at_ms: u64,
    /// How long it had held when the wait was met.
    pub duration_ms: u64,
}

/// What the detector heard.
#[derive(Clone, Debug, PartialEq)]
pub struct Level {
    /// The last window's level (dBFS), or the floor before the first.
    pub rms_dbfs: f64,
    /// The loudest window's RMS (dBFS).
    pub loudest_dbfs: f64,
    /// The largest sample, 0..1 of full scale.
    pub peak: f64,
    /// `peak` in dBFS.
    pub peak_dbfs: f64,
    /// The strongest frequency in the latest sound heard (Hz); `None` when nothing was loud.
    pub peak_hz: Option<f64>,
}

/// The detector: feed it buffers in order, ask it what it heard.
#[derive(Clone, Debug)]
pub struct Detector {
    cfg: Config,
    origin_ns: u64,
    /// Where the next sample is expected (host ns).
    cursor_ns: u64,
    /// Whether idle time counts: a buffer has arrived, or the startup grace has passed.
    live: bool,
    /// A tap rebuild began here and no buffer has come since: idle time past it is unknown.
    rebuild_began_ns: Option<u64>,
    rate: u32,
    /// The current window: its start, sum of squares of every sample, sample count, frames.
    win_start_ns: u64,
    win_sum_sq: f64,
    win_samples: usize,
    win_mono: Vec<f32>,
    active: bool,
    run_start_ns: u64,
    matched: Option<Match>,
    last_dbfs: f64,
    loudest_dbfs: f64,
    peak: f64,
    tail: std::collections::VecDeque<f32>,
    tail_rate: u32,
}

impl Detector {
    /// A detector whose time starts at `origin_ns` (host monotonic ns, the clock the tap stamps).
    pub fn new(cfg: Config, origin_ns: u64) -> Detector {
        Detector {
            cfg,
            origin_ns,
            cursor_ns: origin_ns,
            live: false,
            rebuild_began_ns: None,
            rate: 0,
            win_start_ns: origin_ns,
            win_sum_sq: 0.0,
            win_samples: 0,
            win_mono: Vec::new(),
            active: false,
            run_start_ns: origin_ns,
            matched: None,
            last_dbfs: FLOOR_DBFS,
            loudest_dbfs: FLOOR_DBFS,
            peak: 0.0,
            tail: std::collections::VecDeque::new(),
            tail_rate: 0,
        }
    }

    /// The match, once the wait was met (it stays met).
    pub fn matched(&self) -> Option<Match> {
        self.matched
    }

    /// Feeds one buffer: `pcm` interleaved over `channels`, at `rate`, its first frame at `t_ns`.
    /// A buffer that starts more than a window past where the last ended has silence before it;
    /// one that starts earlier (a late stamp) continues where the last ended.
    pub fn feed(&mut self, t_ns: u64, rate: u32, channels: usize, pcm: &[i16]) -> Option<Match> {
        if rate == 0 || channels == 0 || pcm.len() < channels {
            return self.matched;
        }
        // Any buffer ends a rebuild's unknown time.
        self.rebuild_began_ns = None;
        if !self.live {
            // The time before the first buffer is unknown, not quiet: only the startup grace
            // (`idle_until`) may call a device that sends nothing silent.
            self.live = true;
            self.skip_to(t_ns);
        }
        if rate != self.rate {
            self.drop_window();
            self.rate = rate;
        }
        if t_ns > self.cursor_ns.saturating_add(self.window_ns()) {
            self.quiet_span(t_ns);
        }
        let start = self.cursor_ns;
        let window_frames = (u64::from(rate) * u64::from(self.cfg.window_ms.max(1)) / 1000).max(1) as usize;
        for (i, frame) in pcm.chunks_exact(channels).enumerate() {
            if self.win_mono.is_empty() {
                self.win_start_ns = self.cursor_ns;
            }
            let mut sum = 0.0;
            for &s in frame {
                let v = f64::from(s) / 32768.0;
                self.win_sum_sq += v * v;
                sum += v;
                self.peak = self.peak.max(v.abs());
            }
            self.win_samples += channels;
            self.win_mono.push((sum / channels as f64) as f32);
            self.cursor_ns = start + (i as u64 + 1) * 1_000_000_000 / u64::from(rate);
            if self.win_mono.len() >= window_frames {
                self.close_window();
            }
        }
        self.matched
    }

    /// Where the next sample is expected (the clock the buffers are placed on).
    pub fn cursor_ns(&self) -> u64 {
        self.cursor_ns
    }

    /// The tap was rebuilt (a buffer's `discontinuity`): the time from the cursor to `t_ns` is
    /// unknown, so it is skipped rather than counted as quiet, and the hold starts again there.
    pub fn rebuilt(&mut self, t_ns: u64) {
        self.live = true;
        self.rebuild_began_ns = None;
        self.skip_to(t_ns);
    }

    /// The tap stopped for a rebuild at `t_ns` (the iOS helper's rebuild mark, #3144): from there
    /// until the next buffer, the device's audio is unknown, so [`Detector::idle_until`] counts
    /// idle time as silence only up to the mark (less [`IDLE_SLACK_NS`], as for a running tap).
    /// The next buffer ([`Detector::feed`], after [`Detector::rebuilt`] for one that says it
    /// follows a rebuild) resumes idle accounting.
    pub fn rebuild_began(&mut self, t_ns: u64) {
        self.rebuild_began_ns = Some(self.rebuild_began_ns.map_or(t_ns, |t| t.min(t_ns)));
    }

    /// Skips the unknown time up to `t_ns`: it is neither quiet nor sound, so it counts toward no
    /// hold.
    fn skip_to(&mut self, t_ns: u64) {
        self.drop_window();
        self.cursor_ns = self.cursor_ns.max(t_ns);
        self.run_start_ns = self.run_start_ns.max(self.cursor_ns);
    }

    /// Whether a tone wait can be measured at `rate`: its frequency must be under half the rate
    /// (above it, the measurement aliases and reads another frequency).
    pub fn check_rate(&self, rate: u32) -> Result<(), String> {
        match self.cfg.until {
            Until::Tone(hz) if hz >= f64::from(rate) / 2.0 => {
                Err(format!("tone_hz {hz} is at or above half the stream's sample rate ({rate} Hz): it can't be heard"))
            }
            _ => Ok(()),
        }
    }

    /// Counts the time with no buffers up to `now_ns` less [`IDLE_SLACK_NS`] as silence, once the
    /// tap is known to be live: a buffer has arrived, or [`STARTUP_GRACE_NS`] has passed since the
    /// origin.
    pub fn idle_until(&mut self, now_ns: u64) -> Option<Match> {
        let mut until = now_ns.saturating_sub(IDLE_SLACK_NS);
        if let Some(began) = self.rebuild_began_ns {
            // Rebuilding: only the old tap's time is known, and only once it is live.
            if !self.live {
                return self.matched;
            }
            until = until.min(began.saturating_sub(IDLE_SLACK_NS));
        }
        if !self.live {
            if now_ns.saturating_sub(self.origin_ns) < STARTUP_GRACE_NS {
                return self.matched;
            }
            self.live = true;
        }
        if until > self.cursor_ns {
            self.quiet_span(until);
        }
        self.matched
    }

    /// What it heard so far.
    pub fn level(&self) -> Level {
        let tail: Vec<f32> = self.tail.iter().copied().collect();
        Level {
            rms_dbfs: self.last_dbfs,
            loudest_dbfs: self.loudest_dbfs,
            peak: self.peak,
            peak_dbfs: if self.peak > 0.0 { 20.0 * self.peak.log10() } else { FLOOR_DBFS },
            peak_hz: crate::wav::peak_frequency(&tail, self.tail_rate),
        }
    }

    fn window_ns(&self) -> u64 {
        u64::from(self.cfg.window_ms.max(1)) * 1_000_000
    }

    /// Forgets a part-filled window (a hole or a rate change cuts it).
    fn drop_window(&mut self) {
        self.win_sum_sq = 0.0;
        self.win_samples = 0;
        self.win_mono.clear();
    }

    /// The time from the cursor to `until_ns` had no sound.
    fn quiet_span(&mut self, until_ns: u64) {
        self.drop_window();
        if until_ns <= self.cursor_ns {
            return;
        }
        let start = self.cursor_ns;
        self.cursor_ns = until_ns;
        self.last_dbfs = FLOOR_DBFS;
        self.step(FLOOR_DBFS, start, until_ns);
    }

    /// Measures the full window and moves the state on.
    fn close_window(&mut self) {
        let dbfs = to_dbfs(self.win_sum_sq / self.win_samples.max(1) as f64);
        let level = match self.cfg.until {
            Until::Tone(hz) => {
                let n = self.win_mono.len().max(1) as f64;
                let mono = self.win_mono.iter().map(|&v| f64::from(v) * f64::from(v)).sum::<f64>() / n;
                let tone = tone_mean_square(&self.win_mono, self.rate, hz);
                if mono > 0.0 && tone / mono >= TONE_SHARE { to_dbfs(tone) } else { FLOOR_DBFS }
            }
            Until::Sound | Until::Silence => dbfs,
        };
        self.last_dbfs = dbfs;
        self.loudest_dbfs = self.loudest_dbfs.max(dbfs);
        if dbfs >= self.cfg.threshold_dbfs {
            if self.tail_rate != self.rate {
                self.tail.clear();
                self.tail_rate = self.rate;
            }
            self.tail.extend(self.win_mono.iter().copied());
            let over = self.tail.len().saturating_sub(TAIL);
            self.tail.drain(..over);
        }
        let (start, end) = (self.win_start_ns, self.cursor_ns);
        self.drop_window();
        self.step(level, start, end);
    }

    /// One window's (or quiet span's) `level` over `start..end`: hysteresis, then the hold.
    fn step(&mut self, level: f64, start: u64, end: u64) {
        if !self.active && level >= self.cfg.threshold_dbfs {
            self.active = true;
            self.run_start_ns = start;
        } else if self.active && level < self.cfg.threshold_dbfs - self.cfg.hysteresis_db {
            self.active = false;
            self.run_start_ns = start;
        }
        let wanted = match self.cfg.until {
            Until::Silence => !self.active,
            Until::Sound | Until::Tone(_) => self.active,
        };
        let held = end.saturating_sub(self.run_start_ns);
        if wanted && self.matched.is_none() && held >= self.cfg.min_ms.saturating_mul(1_000_000) {
            self.matched =
                Some(Match { at_ms: self.run_start_ns.saturating_sub(self.origin_ns) / 1_000_000, duration_ms: held / 1_000_000 });
        }
    }
}

/// Where a buffer of `frames` at `rate` starts when the host's stamps can't be trusted (another
/// process's clock, as emu's on Windows): it ended when it arrived at `arrival_ns`. It continues
/// at `cursor_ns` unless that leaves a hole of more than [`IDLE_SLACK_NS`], which is real
/// silence; delivery jitter is never a hole.
pub fn arrival_start_ns(arrival_ns: u64, frames: usize, rate: u32, cursor_ns: u64) -> u64 {
    let len = if rate == 0 { 0 } else { frames as u64 * 1_000_000_000 / u64::from(rate) };
    let start = arrival_ns.saturating_sub(len);
    if start > cursor_ns.saturating_add(IDLE_SLACK_NS) { start } else { cursor_ns }
}

/// A mean square (0..1 of full scale squared) in dBFS, floored at [`FLOOR_DBFS`].
fn to_dbfs(mean_square: f64) -> f64 {
    if mean_square > 0.0 { (10.0 * mean_square.log10()).max(FLOOR_DBFS) } else { FLOOR_DBFS }
}

/// The mean square of the `hz` component of `x` (mono, at `rate`) by Goertzel: a sine of
/// amplitude A there gives A^2 / 2, its RMS squared.
fn tone_mean_square(x: &[f32], rate: u32, hz: f64) -> f64 {
    if x.is_empty() || rate == 0 {
        return 0.0;
    }
    let coeff = 2.0 * (2.0 * std::f64::consts::PI * hz / f64::from(rate)).cos();
    let (mut s1, mut s2) = (0.0f64, 0.0f64);
    for &v in x {
        let s = f64::from(v) + coeff * s1 - s2;
        s2 = s1;
        s1 = s;
    }
    let power = (s1 * s1 + s2 * s2 - coeff * s1 * s2).max(0.0);
    let n = x.len() as f64;
    2.0 * power / (n * n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wav::tone_s16;

    const RATE: u32 = 48_000;
    const MS: u64 = 1_000_000;
    /// An origin far from zero, as a host clock's is.
    const T0: u64 = 5_000_000_000;

    fn silence(seconds: f64) -> Vec<i16> {
        vec![0; (f64::from(RATE) * seconds) as usize * 2]
    }

    /// Deterministic white noise at `amplitude` (peak, 0..1), stereo.
    fn noise(seconds: f64, amplitude: f64, seed: u64) -> Vec<i16> {
        let mut x = seed.max(1);
        (0..(f64::from(RATE) * seconds) as usize * 2)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let u = (x >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0;
                (u * amplitude * 32767.0) as i16
            })
            .collect()
    }

    fn mix(a: &[i16], b: &[i16]) -> Vec<i16> {
        a.iter().zip(b).map(|(&x, &y)| x.saturating_add(y)).collect()
    }

    /// Feeds `pcm` in 10 ms buffers from `t_ns`, as a tap does; the first match and the time after.
    fn feed_all(d: &mut Detector, t_ns: u64, pcm: &[i16]) -> (Option<Match>, u64) {
        let per = (RATE / 100) as usize * 2;
        let mut t = t_ns;
        let mut first = None;
        for chunk in pcm.chunks(per) {
            let m = d.feed(t, RATE, 2, chunk);
            first = first.or(m);
            t += (chunk.len() / 2) as u64 * 1_000_000_000 / u64::from(RATE);
        }
        (first, t)
    }

    fn detector(until: Until) -> Detector {
        Detector::new(Config::new(until), T0)
    }

    #[test]
    fn until_parses_and_says_what_is_wrong() {
        assert_eq!(Until::parse("sound", None), Ok(Until::Sound));
        assert_eq!(Until::parse("silence", Some(5.0)), Ok(Until::Silence));
        assert_eq!(Until::parse("tone", Some(1000.0)), Ok(Until::Tone(1000.0)));
        assert!(Until::parse("tone", None).expect_err("refused").contains("tone_hz"));
        assert!(Until::parse("tone", Some(-1.0)).expect_err("refused").contains("positive"));
        assert!(Until::parse("loud", None).expect_err("refused").contains("sound, silence or tone"));
        assert_eq!(Config::new(Until::Silence).min_ms, 500);
        assert_eq!(Config::new(Until::Sound).min_ms, 0);
    }

    #[test]
    fn a_tone_is_sound_from_its_first_window() {
        let mut d = detector(Until::Sound);
        let (m, _) = feed_all(&mut d, T0, &tone_s16(1000.0, RATE, 2, 0.5, 0.5));
        let m = m.expect("sound");
        assert_eq!(m.at_ms, 0);
        let level = d.level();
        assert!((level.rms_dbfs - -9.03).abs() < 0.5, "a 0.5 sine is -9 dBFS: {}", level.rms_dbfs);
        assert!((level.peak - 0.5).abs() < 0.01, "{}", level.peak);
        assert!((level.peak_dbfs - -6.02).abs() < 0.1, "{}", level.peak_dbfs);
        let hz = level.peak_hz.expect("a tone");
        assert!((hz - 1000.0).abs() < 5.0, "{hz}");
    }

    #[test]
    fn a_tone_after_silence_is_met_where_it_starts() {
        let mut d = detector(Until::Sound);
        let (m, t) = feed_all(&mut d, T0, &silence(0.3));
        assert_eq!(m, None);
        let (m, _) = feed_all(&mut d, t, &tone_s16(440.0, RATE, 2, 0.2, 0.3));
        let m = m.expect("sound");
        assert!((290..=310).contains(&m.at_ms), "{m:?}");
    }

    #[test]
    fn silence_is_never_sound_and_is_silence_after_the_hold() {
        let mut d = detector(Until::Sound);
        assert_eq!(feed_all(&mut d, T0, &silence(1.0)).0, None);
        assert_eq!(d.level().rms_dbfs, FLOOR_DBFS);
        assert_eq!(d.level().peak_hz, None);
        let mut d = detector(Until::Silence);
        let (m, _) = feed_all(&mut d, T0, &silence(1.0));
        let m = m.expect("silence");
        assert_eq!(m.at_ms, 0);
        assert!((500..=520).contains(&m.duration_ms), "met once held 500 ms: {m:?}");
        let mut d = detector(Until::Silence);
        assert_eq!(feed_all(&mut d, T0, &silence(0.4)).0, None, "not held long enough");
    }

    #[test]
    fn noise_is_sound_but_not_a_tone_and_quiet_noise_is_neither() {
        let loud = noise(0.5, 0.2, 7);
        let mut d = detector(Until::Sound);
        assert!(feed_all(&mut d, T0, &loud).0.is_some(), "noise at about -19 dBFS is sound");
        let mut d = detector(Until::Tone(1000.0));
        assert_eq!(feed_all(&mut d, T0, &loud).0, None, "white noise has no 1 kHz tone");
        let quiet = noise(0.5, 0.001, 9);
        let mut d = detector(Until::Sound);
        assert_eq!(feed_all(&mut d, T0, &quiet).0, None, "noise at about -65 dBFS is under -50");
        let mut d = detector(Until::Silence);
        assert!(feed_all(&mut d, T0, &quiet).0.is_some(), "and counts as silence");
    }

    #[test]
    fn a_tone_in_noise_is_found_by_its_frequency_only() {
        let pcm = mix(&tone_s16(1000.0, RATE, 2, 0.5, 0.3), &noise(0.5, 0.1, 3));
        let mut d = detector(Until::Tone(1000.0));
        let m = feed_all(&mut d, T0, &pcm).0.expect("the 1 kHz tone");
        assert_eq!(m.at_ms, 0);
        let mut d = detector(Until::Tone(1500.0));
        assert_eq!(feed_all(&mut d, T0, &pcm).0, None, "no 1.5 kHz tone in it");
        let mut d = detector(Until::Tone(1000.0));
        assert_eq!(feed_all(&mut d, T0, &tone_s16(1000.0, RATE, 2, 0.5, 0.001)).0, None, "a tone under the threshold");
    }

    #[test]
    fn a_tone_that_stops_is_silence_from_where_it_stopped() {
        let mut pcm = tone_s16(880.0, RATE, 2, 0.6, 0.4);
        pcm.extend(silence(1.0));
        let mut d = Detector::new(Config { min_ms: 300, ..Config::new(Until::Silence) }, T0);
        // Quiet before the tone doesn't count: the tone starts at once here, so the run that
        // meets the wait is the one after it.
        let m = feed_all(&mut d, T0, &pcm).0.expect("silence");
        assert!((600..=620).contains(&m.at_ms), "{m:?}");
        assert!((300..=320).contains(&m.duration_ms), "{m:?}");
    }

    #[test]
    fn speech_like_bursts_hold_off_silence_until_they_end() {
        // 150 ms bursts with 100 ms gaps, five times, then quiet.
        let mut pcm = Vec::new();
        for i in 0..5 {
            pcm.extend(mix(&tone_s16(300.0 + 40.0 * f64::from(i), RATE, 2, 0.15, 0.3), &noise(0.15, 0.05, i as u64 + 1)));
            pcm.extend(silence(0.1));
        }
        pcm.extend(silence(0.5));
        let mut d = Detector::new(Config { min_ms: 300, ..Config::new(Until::Silence) }, T0);
        let m = feed_all(&mut d, T0, &pcm).0.expect("silence after the last burst");
        // The last burst ends at 4 * 250 + 150 = 1150 ms.
        assert!((1150..=1170).contains(&m.at_ms), "{m:?}");
        let mut d = Detector::new(Config { min_ms: 100, ..Config::new(Until::Sound) }, T0);
        let m = feed_all(&mut d, T0, &pcm).0.expect("a burst held 100 ms");
        assert_eq!(m.at_ms, 0);
        assert!((100..=120).contains(&m.duration_ms), "{m:?}");
    }

    #[test]
    fn hysteresis_keeps_a_level_hovering_under_the_threshold_active() {
        // -50 dBFS threshold, 6 dB down to turn quiet: a tone at about -45, then about -53 (still
        // active), then about -63 (quiet).
        let amp = |dbfs: f64| 10f64.powf(dbfs / 20.0) * std::f64::consts::SQRT_2;
        let mut d = Detector::new(Config { min_ms: 200, ..Config::new(Until::Silence) }, T0);
        let (m, t) = feed_all(&mut d, T0, &tone_s16(500.0, RATE, 2, 0.3, amp(-45.0)));
        assert_eq!(m, None);
        let (m, t) = feed_all(&mut d, t, &tone_s16(500.0, RATE, 2, 0.5, amp(-53.0)));
        assert_eq!(m, None, "within the hysteresis: still sound");
        let (m, _) = feed_all(&mut d, t, &tone_s16(500.0, RATE, 2, 0.5, amp(-63.0)));
        let m = m.expect("quiet below -56");
        assert!((800..=820).contains(&m.at_ms), "{m:?}");
    }

    #[test]
    fn time_with_no_buffers_is_silence() {
        // A tone, then nothing at all: the idle time past the slack counts.
        let mut d = Detector::new(Config { min_ms: 300, ..Config::new(Until::Silence) }, T0);
        let (m, t) = feed_all(&mut d, T0, &tone_s16(1000.0, RATE, 2, 0.2, 0.5));
        assert_eq!(m, None);
        assert_eq!(d.idle_until(t + 400 * MS), None, "200 ms counted, under the hold");
        let m = d.idle_until(t + 600 * MS).expect("400 ms counted");
        assert_eq!(m.at_ms, 200);
        // A device that never played: silence from the origin, once past the startup grace.
        let mut d = detector(Until::Silence);
        assert_eq!(d.idle_until(T0 + 600 * MS), None);
        assert_eq!(d.idle_until(T0 + 1_100 * MS).map(|m| m.at_ms), Some(0));
        // A hole between buffers counts too.
        let mut d = Detector::new(Config { min_ms: 300, ..Config::new(Until::Silence) }, T0);
        let (_, t) = feed_all(&mut d, T0, &tone_s16(1000.0, RATE, 2, 0.2, 0.5));
        let m = d.feed(t + 400 * MS, RATE, 2, &silence(0.01)).expect("the hole was quiet");
        assert_eq!(m.at_ms, 200);
        // And sound is never made of idle time.
        let mut d = detector(Until::Sound);
        assert_eq!(d.idle_until(T0 + 10_000 * MS), None);
    }

    #[test]
    fn a_tap_that_has_not_delivered_is_not_known_to_be_quiet() {
        // An iOS helper still starting: 700 ms with no buffer must not meet a 500 ms silence wait.
        let mut d = detector(Until::Silence);
        assert_eq!(d.idle_until(T0 + 700 * MS), None);
        assert_eq!(d.idle_until(T0 + 990 * MS), None);
        // A device that sends nothing at all is quiet once the grace has passed.
        let m = d.idle_until(T0 + 1_800 * MS).expect("quiet once the grace passed");
        assert_eq!(m.at_ms, 0);
        // A buffer proves the tap live: idle time counts from then on.
        let mut d = Detector::new(Config { min_ms: 300, ..Config::new(Until::Silence) }, T0);
        let (_, t) = feed_all(&mut d, T0, &tone_s16(1000.0, RATE, 2, 0.05, 0.5));
        assert!(d.idle_until(t + 600 * MS).is_some());
        // A rebuild's gap is skipped, not counted as quiet.
        let mut d = Detector::new(Config { min_ms: 300, ..Config::new(Until::Silence) }, T0);
        let (_, t) = feed_all(&mut d, T0, &tone_s16(1000.0, RATE, 2, 0.1, 0.5));
        d.rebuilt(t + 2_000 * MS);
        assert_eq!(d.cursor_ns(), t + 2_000 * MS);
        assert_eq!(d.matched(), None);
    }

    #[test]
    fn a_late_first_buffer_does_not_back_fill_quiet() {
        // An iOS helper whose first buffer comes 600 ms after the origin while a tone plays: the
        // time before it is unknown, so a 500 ms silence wait is not met.
        let mut d = detector(Until::Silence);
        let (m, t) = feed_all(&mut d, T0 + 600 * MS, &tone_s16(440.0, RATE, 2, 0.5, 0.5));
        assert_eq!(m, None, "sound is playing");
        assert_eq!(d.idle_until(t + 100 * MS), None);
        // A late first buffer of silence holds from where it starts, not from the origin.
        let mut d = detector(Until::Silence);
        let m = feed_all(&mut d, T0 + 600 * MS, &silence(1.0)).0.expect("silence");
        assert!((600..=620).contains(&m.at_ms), "{m:?}");
        assert!((500..=520).contains(&m.duration_ms), "{m:?}");
    }

    #[test]
    fn a_rebuild_gap_does_not_count_toward_the_hold() {
        // Quiet, a 600 ms rebuild, then 20 ms of quiet: not a 500 ms hold of known audio.
        let mut d = detector(Until::Silence);
        let (m, t) = feed_all(&mut d, T0, &silence(0.1));
        assert_eq!(m, None);
        d.rebuilt(t + 600 * MS);
        assert_eq!(d.feed(t + 600 * MS, RATE, 2, &silence(0.02)), None);
        let m = feed_all(&mut d, t + 620 * MS, &silence(0.5)).0.expect("held 500 ms after the rebuild");
        assert!((700..=720).contains(&m.at_ms), "{m:?}");
    }

    /// #3144: a rebuild longer than the hold, marked as it begins, can't meet a silence wait
    /// while sound plays on either side of it.
    #[test]
    fn a_marked_rebuild_is_unknown_time_not_silence() {
        let mut d = detector(Until::Silence);
        let (m, t) = feed_all(&mut d, T0, &tone_s16(440.0, RATE, 2, 0.3, 0.5));
        assert_eq!(m, None, "sound is playing");
        d.rebuild_began(t);
        // 2 s with no buffers while the tap rebuilds: polled as `audio_wait` does.
        for ms in (20..=2_000).step_by(20) {
            assert_eq!(d.idle_until(t + ms * MS), None, "{ms} ms into the rebuild");
        }
        d.rebuilt(t + 2_000 * MS);
        let (m, t) = feed_all(&mut d, t + 2_000 * MS, &tone_s16(440.0, RATE, 2, 0.3, 0.5));
        assert_eq!(m, None, "sound after the rebuild too");
        // The first buffer resumes idle accounting: a tap that then goes quiet meets the wait.
        let m = d.idle_until(t + 800 * MS).expect("quiet after the rebuilt tap's last buffer");
        assert!(m.at_ms >= 2_600, "{m:?}");
    }

    /// A mark before any buffer (a rebuild while the helper starts) holds off the startup grace
    /// too, until a buffer comes.
    #[test]
    fn a_rebuild_mark_before_the_first_buffer_holds_off_the_grace() {
        let mut d = detector(Until::Silence);
        d.rebuild_began(T0 + 300 * MS);
        assert_eq!(d.idle_until(T0 + 3_000 * MS), None, "past the grace, but rebuilding");
        let (m, t) = feed_all(&mut d, T0 + 3_000 * MS, &tone_s16(440.0, RATE, 2, 0.2, 0.5));
        assert_eq!(m, None);
        assert!(d.idle_until(t + 800 * MS).is_some(), "a buffer ends the rebuild even without its flag");
    }

    /// The review of #3138: one detector fed 48 kHz, then 44.1 kHz (a tap rebuilt at another rate)
    /// cuts its windows at the new rate and names the tone from the new rate's samples.
    #[test]
    fn a_sample_rate_change_mid_wait_keeps_measuring() {
        let feed_at = |d: &mut Detector, t_ns: u64, rate: u32, pcm: &[i16]| {
            let per = (rate / 100) as usize * 2;
            let mut t = t_ns;
            let mut first = None;
            for chunk in pcm.chunks(per) {
                first = first.or(d.feed(t, rate, 2, chunk));
                t += (chunk.len() / 2) as u64 * 1_000_000_000 / u64::from(rate);
            }
            (first, t)
        };
        // A 1 kHz tone at 48 kHz, then a 2 kHz tone at 44.1 kHz: the tone wait for 2 kHz is met
        // only after the change, where the 44.1 kHz audio starts.
        let mut d = Detector::new(Config { min_ms: 100, ..Config::new(Until::Tone(2_000.0)) }, T0);
        let (m, t) = feed_at(&mut d, T0, 48_000, &tone_s16(1_000.0, 48_000, 2, 0.3, 0.5));
        assert_eq!(m, None, "no 2 kHz at 48 kHz");
        let (m, _) = feed_at(&mut d, t, 44_100, &tone_s16(2_000.0, 44_100, 2, 0.3, 0.5));
        let m = m.expect("2 kHz at 44.1 kHz");
        assert!((300..=320).contains(&m.at_ms), "{m:?}");
        assert!((100..=120).contains(&m.duration_ms), "{m:?}");
        // The tail is the new rate's: the strongest frequency is 2 kHz, not one read at 48 kHz.
        let hz = d.level().peak_hz.expect("a tone");
        assert!((hz - 2_000.0).abs() < 10.0, "{hz}");
        // A silence wait across the change: sound at 48 kHz, quiet at 44.1 kHz, held from the change.
        let mut d = Detector::new(Config { min_ms: 300, ..Config::new(Until::Silence) }, T0);
        let (_, t) = feed_at(&mut d, T0, 48_000, &tone_s16(440.0, 48_000, 2, 0.3, 0.5));
        let (m, _) = feed_at(&mut d, t, 44_100, &vec![0; 44_100 / 2 * 2]);
        let m = m.expect("quiet at 44.1 kHz");
        assert!((300..=320).contains(&m.at_ms), "{m:?}");
        assert!((300..=320).contains(&m.duration_ms), "{m:?}");
    }

    #[test]
    fn a_tone_under_the_floor_is_refused() {
        assert!(Until::parse("tone", Some(20.0)).expect_err("refused").contains("50 Hz"));
        assert_eq!(Until::parse("tone", Some(50.0)), Ok(Until::Tone(50.0)));
    }

    #[test]
    fn a_tone_is_found_at_44100_and_16000_hz() {
        for rate in [44_100u32, 16_000] {
            let mut d = detector(Until::Tone(1000.0));
            let pcm = tone_s16(1000.0, rate, 2, 0.2, 0.5);
            let per = (rate / 100) as usize * 2;
            let mut t = T0;
            let mut m = None;
            for chunk in pcm.chunks(per) {
                m = m.or(d.feed(t, rate, 2, chunk));
                t += (chunk.len() / 2) as u64 * 1_000_000_000 / u64::from(rate);
            }
            assert_eq!(m.map(|m| m.at_ms), Some(0), "{rate} Hz");
            let hz = d.level().peak_hz.expect("a tone");
            assert!((hz - 1000.0).abs() < 10.0, "{rate} Hz: {hz}");
            let mut d = detector(Until::Tone(1500.0));
            assert_eq!(d.feed(T0, rate, 2, &pcm), None, "{rate} Hz: no 1.5 kHz in it");
        }
    }

    #[test]
    fn a_tone_at_or_over_half_the_rate_is_refused() {
        let d = detector(Until::Tone(24_000.0));
        assert!(d.check_rate(48_000).expect_err("at Nyquist").contains("half"));
        assert!(d.check_rate(44_100).is_err());
        assert!(detector(Until::Tone(18_000.0)).check_rate(48_000).is_ok());
        assert!(detector(Until::Sound).check_rate(8_000).is_ok());
    }

    #[test]
    fn arrival_placement_ignores_the_stamp_and_keeps_jitter_out_of_holes() {
        // 10 ms of 48 kHz arriving at 1 s: it started at 990 ms.
        assert_eq!(arrival_start_ns(T0 + 1_000 * MS, 480, RATE, T0 + 100 * MS), T0 + 990 * MS);
        // A late arrival within the slack continues the cursor.
        assert_eq!(arrival_start_ns(T0 + 130 * MS, 480, RATE, T0 + 100 * MS), T0 + 100 * MS);
        assert_eq!(arrival_start_ns(5, 480, 0, 0), 0);
    }

    #[test]
    fn a_met_wait_stays_met_and_overlapping_buffers_continue() {
        let mut d = detector(Until::Sound);
        let (m, t) = feed_all(&mut d, T0, &tone_s16(1000.0, RATE, 2, 0.1, 0.5));
        assert_eq!(m.map(|m| m.at_ms), Some(0));
        // A late buffer stamped before the cursor continues it rather than going back.
        assert_eq!(d.feed(t - 5 * MS, RATE, 2, &silence(0.5)).map(|m| m.at_ms), Some(0));
        assert_eq!(d.matched().map(|m| m.at_ms), Some(0));
    }
}
