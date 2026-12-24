//! What a device's microphone hears when simee feeds it (`mic_source`, #2948, #2520): the source a
//! call names, how it plays (looped, after a delay, for a time) and the samples it gives.
//!
//! Both platforms take the same source and play it the same way, on the clock of whoever records:
//! the source's first sample is the first one an app records, and it stands still while nothing
//! records. iOS's in-app shim renders it in C from a file (`sim_audio::mic`); on Android emu does,
//! from its console's `audio mic` ([`Source::console`], [`parse_console`]) with a [`Player`].

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

/// The rate sources are played at; whoever records resamples to its own.
pub const RATE: u32 = 48_000;
/// The longest file source, in seconds (48 kHz float: 115 MB).
pub const MAX_SECONDS: u64 = 600;
/// The largest WAV file read: [`MAX_SECONDS`] of 48 kHz stereo at 32 bits, and its header.
pub const MAX_FILE_BYTES: u64 = MAX_SECONDS * 48_000 * 2 * 4 + 65_536;
/// The largest gain: +20 dB. Louder than full scale is clipped.
pub const MAX_GAIN: f64 = 10.0;
/// The longest delay before a source starts.
pub const MAX_DELAY_MS: u64 = 60_000;
/// The longest a source may be asked to play.
pub const MAX_DURATION_MS: u64 = 3_600_000;
/// A tone's frequency and gain when the call gives none.
const DEFAULT_HZ: f64 = 440.0;
const DEFAULT_TONE_GAIN: f64 = 0.5;

/// What a microphone gives.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// The device's own input again.
    Off,
    /// Zeros: a call can start on a host with no sound.
    Silence,
    /// A sine at `hz`, `gain` of full scale.
    Tone { hz: f64, gain: f64 },
    /// A WAV file on the host, at `gain`.
    File { path: PathBuf, gain: f64 },
}

/// How a source plays, in the time of whoever records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Play {
    /// A file starts again at its end; without it the file plays once, then silence.
    pub looped: bool,
    /// Silence before the source's first sample.
    pub delay_ms: u64,
    /// How long the source plays after the delay; `None` for no limit.
    pub duration_ms: Option<u64>,
}

impl Default for Play {
    fn default() -> Self {
        Play { looped: true, delay_ms: 0, duration_ms: None }
    }
}

impl Play {
    /// The play a call asks for: `loop`, `delay_ms` and `duration_ms`, each optional.
    pub fn parse(looped: Option<bool>, delay_ms: Option<u64>, duration_ms: Option<u64>) -> Result<Self, String> {
        let delay_ms = delay_ms.unwrap_or(0);
        if delay_ms > MAX_DELAY_MS {
            return Err(format!("delay_ms must be 0 to {MAX_DELAY_MS}, not {delay_ms}"));
        }
        if let Some(d) = duration_ms.filter(|d| !(1..=MAX_DURATION_MS).contains(d)) {
            return Err(format!("duration_ms must be 1 to {MAX_DURATION_MS}, not {d}"));
        }
        Ok(Play { looped: looped.unwrap_or(true), delay_ms, duration_ms })
    }
}

impl Source {
    /// The source a call names: `kind` is off, silence, tone or file; `hz` and `gain` are a tone's
    /// (440 Hz, 0.5) and `gain` a file's (1.0); `path` is a file's absolute path. A tone's gain is
    /// at most 1 (it would only clip); a file's may amplify a quiet recording.
    pub fn parse(kind: &str, hz: Option<f64>, gain: Option<f64>, path: Option<&str>) -> Result<Self, String> {
        let gain_of = |default: f64, max: f64| -> Result<f64, String> {
            let g = gain.unwrap_or(default);
            if (0.0..=max).contains(&g) { Ok(g) } else { Err(format!("gain must be 0 to {max} (1 is full scale), not {g}")) }
        };
        let only = |what: &str, given: bool| -> Result<(), String> {
            if given { Err(format!("`{what}` doesn't apply to source {kind}")) } else { Ok(()) }
        };
        match kind {
            "off" | "silence" => {
                only("hz", hz.is_some())?;
                only("gain", gain.is_some())?;
                only("path", path.is_some())?;
                Ok(if kind == "off" { Self::Off } else { Self::Silence })
            }
            "tone" => {
                only("path", path.is_some())?;
                let hz = hz.unwrap_or(DEFAULT_HZ);
                // Up to the Nyquist rate of the slowest input a simulator runs (44.1 kHz).
                if !(1.0..=22_050.0).contains(&hz) {
                    return Err(format!("hz must be 1 to 22050, not {hz}"));
                }
                Ok(Self::Tone { hz, gain: gain_of(DEFAULT_TONE_GAIN, 1.0)? })
            }
            "file" => {
                only("hz", hz.is_some())?;
                let path = path.ok_or("source file needs `path`: a WAV file on the host")?;
                let p = Path::new(path);
                if !p.is_absolute() {
                    return Err(format!("path must be absolute, not `{path}`"));
                }
                Ok(Self::File { path: p.to_path_buf(), gain: gain_of(1.0, MAX_GAIN)? })
            }
            other => Err(format!("source must be off, silence, tone or file, not `{other}`")),
        }
    }

    /// The source's name, as the call gives it.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Silence => "silence",
            Self::Tone { .. } => "tone",
            Self::File { .. } => "file",
        }
    }

    /// The source as a reply: `{source, hz, gain, path}`, null where it has none.
    pub fn describe(&self) -> Value {
        let (hz, gain, path) = match self {
            Self::Off | Self::Silence => (None, None, None),
            Self::Tone { hz, gain } => (Some(*hz), Some(*gain), None),
            Self::File { path, gain } => (None, Some(*gain), Some(path.display().to_string())),
        };
        json!({"source": self.kind(), "hz": hz, "gain": gain, "path": path})
    }

    /// emu's console words for this source and `play`, after `audio mic`: `tone hz=440 gain=0.5
    /// loop=1 delay_ms=0`. A path's whitespace and `%` are `%XX`-escaped: the console splits a
    /// line on whitespace.
    pub fn console(&self, play: Play) -> Result<String, String> {
        let mut out = self.kind().to_owned();
        match self {
            Self::Off => return Ok(out),
            Self::Silence => {}
            Self::Tone { hz, gain } => out.push_str(&format!(" hz={hz} gain={gain}")),
            Self::File { path, gain } => {
                let text = path.to_str().ok_or_else(|| format!("{}: not UTF-8", path.display()))?;
                out.push_str(&format!(" gain={gain} path={}", escape(text)));
            }
        }
        out.push_str(&format!(" loop={} delay_ms={}", u8::from(play.looped), play.delay_ms));
        if let Some(d) = play.duration_ms {
            out.push_str(&format!(" duration_ms={d}"));
        }
        Ok(out)
    }
}

/// `text` with `%`, whitespace and control characters as `%XX` of their UTF-8 bytes.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c == '%' || c.is_whitespace() || c.is_control() {
            let mut buf = [0u8; 4];
            for b in c.encode_utf8(&mut buf).bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// [`escape`]'s text back.
fn unescape(text: &str) -> Result<String, String> {
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(b) = bytes.next() {
        if b != b'%' {
            out.push(b);
            continue;
        }
        let mut digit = || bytes.next().and_then(|c| char::from(c).to_digit(16));
        let (Some(hi), Some(lo)) = (digit(), digit()) else { return Err(format!("`{text}`: `%` needs two hex digits")) };
        out.push((hi * 16 + lo) as u8);
    }
    String::from_utf8(out).map_err(|_| format!("`{text}`: not UTF-8"))
}

/// Parses the console's words after `audio mic` ([`Source::console`]).
pub fn parse_console(words: &[&str]) -> Result<(Source, Play), String> {
    let (&kind, rest) = words.split_first().ok_or("no source")?;
    let (mut hz, mut gain, mut path) = (None, None, None);
    let (mut looped, mut delay, mut duration) = (None, None, None);
    for word in rest {
        let (key, value) = word.split_once('=').ok_or_else(|| format!("`{word}` isn't key=value"))?;
        let number = || value.parse::<f64>().map_err(|_| format!("{key} must be a number, not `{value}`"));
        let whole = || value.parse::<u64>().map_err(|_| format!("{key} must be a whole number, not `{value}`"));
        match key {
            "hz" => hz = Some(number()?),
            "gain" => gain = Some(number()?),
            "path" => path = Some(unescape(value)?),
            "loop" => looped = Some(whole()? != 0),
            "delay_ms" => delay = Some(whole()?),
            "duration_ms" => duration = Some(whole()?),
            _ => return Err(format!("unknown key `{key}`")),
        }
    }
    Ok((Source::parse(kind, hz, gain, path.as_deref())?, Play::parse(looped, delay, duration)?))
}

/// What a source is doing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    /// No source is set.
    #[default]
    Off,
    /// Nothing is recording: the source stands where it is, at its start if nothing has yet.
    Waiting,
    /// An app is recording it.
    Playing,
    /// It has played out: silence until another source or off.
    Ended,
}

impl State {
    const ALL: [State; 4] = [Self::Off, Self::Waiting, Self::Playing, Self::Ended];

    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Waiting => "waiting",
            Self::Playing => "playing",
            Self::Ended => "ended",
        }
    }
}

/// emu's microphone, as `audio mic status` reports it.
#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub source: Source,
    pub play: Play,
    pub state: State,
    /// How much of the source (its delay counted) apps have recorded.
    pub heard_ms: u64,
}

impl Default for Status {
    fn default() -> Self {
        Status { source: Source::Off, play: Play::default(), state: State::Off, heard_ms: 0 }
    }
}

impl Status {
    /// The console's reply, a line each.
    pub fn lines(&self) -> Result<Vec<String>, String> {
        Ok(vec![
            format!("mic: {}", self.state.name()),
            format!("heard_ms: {}", self.heard_ms),
            format!("source: {}", self.source.console(self.play)?),
        ])
    }

    /// [`lines`](Self::lines) back.
    pub fn parse(lines: &[String]) -> Result<Status, String> {
        let value = |key: &str| {
            let found = lines.iter().find_map(|l| l.strip_prefix(key)?.strip_prefix(": "));
            found.ok_or_else(|| format!("emu's microphone status has no `{key}`: {}", lines.join(" ")))
        };
        let (state, heard) = (value("mic")?, value("heard_ms")?);
        let state = State::ALL.into_iter().find(|s| s.name() == state).ok_or_else(|| format!("unknown microphone state `{state}`"))?;
        let heard_ms = heard.parse().map_err(|_| format!("heard_ms isn't a number: `{heard}`"))?;
        let (source, play) = parse_console(&value("source")?.split_whitespace().collect::<Vec<_>>())?;
        Ok(Status { source, play, state, heard_ms })
    }
}

/// A WAV file's audio as a source plays it: mono (the channels averaged) at [`RATE`]. At most
/// [`MAX_SECONDS`]; an empty file is refused (it would loop nothing).
pub fn samples(wav: &[u8]) -> Result<Vec<f32>, String> {
    let parsed = crate::wav::parse(wav)?;
    let frames = parsed.frames();
    if frames == 0 {
        return Err("the WAV file has no samples".into());
    }
    if frames / u64::from(parsed.rate) > MAX_SECONDS {
        return Err(format!("the WAV file is {} s long; a source is at most {MAX_SECONDS} s", frames / u64::from(parsed.rate)));
    }
    Ok(parsed.mono_at(RATE))
}

/// Reads the WAV file at `path` ([`samples`]): a regular file of at most [`MAX_FILE_BYTES`].
pub fn read_file(path: &Path) -> Result<Vec<f32>, String> {
    use std::io::Read as _;
    let at = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    // Checked before opening: opening a FIFO would wait for its writer.
    if !std::fs::metadata(path).map_err(|e| at(&e))?.is_file() {
        return Err(at(&"not a regular file"));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path).map_err(|e| at(&e))?.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes).map_err(|e| at(&e))?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(at(&format!("larger than {MAX_FILE_BYTES} bytes")));
    }
    samples(&bytes).map_err(|e| at(&e))
}

/// Gives a source's samples in order, at [`RATE`].
#[derive(Clone, Debug)]
pub struct Player {
    tone: Option<f64>,
    gain: f32,
    file: Vec<f32>,
    looped: bool,
    delay: u64,
    /// The frame the source ends at, counted with the delay; `None` when it doesn't.
    end: Option<u64>,
    at: u64,
}

impl Player {
    /// A player of `source` with `file`'s samples ([`read_file`]; empty for the other sources).
    pub fn new(source: &Source, play: Play, file: Vec<f32>) -> Player {
        let frames = |ms: u64| ms.saturating_mul(u64::from(RATE)) / 1000;
        let (tone, gain) = match source {
            Source::Tone { hz, gain } => (Some(*hz), *gain),
            Source::File { gain, .. } => (None, *gain),
            Source::Off | Source::Silence => (None, 0.0),
        };
        let delay = frames(play.delay_ms);
        let once = (matches!(source, Source::File { .. }) && !play.looped).then_some(file.len() as u64);
        let length = match (once, play.duration_ms.map(frames)) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        Player { tone, gain: gain as f32, file, looped: play.looped, delay, end: length.map(|l| delay.saturating_add(l)), at: 0 }
    }

    /// Whether the source has ended: what [`fill`](Self::fill) gives from here is silence.
    pub fn ended(&self) -> bool {
        self.end.is_some_and(|end| self.at >= end)
    }

    /// The next samples, in -1..1.
    pub fn fill(&mut self, out: &mut [f32]) {
        for s in out {
            *s = self.next_sample();
        }
    }

    fn next_sample(&mut self) -> f32 {
        let at = self.at;
        self.at += 1;
        if at < self.delay || self.end.is_some_and(|end| at >= end) {
            return 0.0;
        }
        let n = at - self.delay;
        let value = match self.tone {
            // The phase from the frame number alone, reduced first so hours of frames keep their precision.
            Some(hz) => (std::f64::consts::TAU * (n as f64 * hz / f64::from(RATE)).fract()).sin() as f32,
            None if self.file.is_empty() => 0.0,
            None if self.looped => self.file[(n % self.file.len() as u64) as usize],
            None => usize::try_from(n).ok().and_then(|n| self.file.get(n)).copied().unwrap_or(0.0),
        };
        (value * self.gain).clamp(-1.0, 1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_is_parsed_with_its_defaults_and_ranges() {
        assert_eq!(Source::parse("tone", None, None, None), Ok(Source::Tone { hz: 440.0, gain: 0.5 }));
        assert_eq!(Source::parse("tone", Some(660.0), Some(0.25), None), Ok(Source::Tone { hz: 660.0, gain: 0.25 }));
        assert_eq!(Source::parse("silence", None, None, None), Ok(Source::Silence));
        assert_eq!(Source::parse("off", None, None, None), Ok(Source::Off));
        // A platform-absolute path: `/tmp/a.wav` has no drive prefix, so it isn't absolute on Windows.
        let wav = std::env::temp_dir().join("a.wav");
        assert_eq!(Source::parse("file", None, None, wav.to_str()), Ok(Source::File { path: wav.clone(), gain: 1.0 }));
        assert_eq!(Source::parse("file", None, Some(10.0), wav.to_str()), Ok(Source::File { path: wav.clone(), gain: 10.0 }));
        assert!(Source::parse("file", None, Some(10.5), wav.to_str()).expect_err("refused").contains("gain must be 0 to 10"));
        assert!(Source::parse("tone", Some(0.0), None, None).expect_err("refused").contains("hz must be"));
        assert!(Source::parse("tone", Some(30_000.0), None, None).expect_err("refused").contains("hz must be"));
        assert!(Source::parse("tone", None, Some(1.5), None).expect_err("refused").contains("gain must be 0 to 1 "));
        assert!(Source::parse("tone", None, Some(f64::NAN), None).is_err());
        assert!(Source::parse("file", None, None, None).expect_err("refused").contains("needs `path`"));
        assert!(Source::parse("file", None, None, Some("a.wav")).expect_err("refused").contains("absolute"));
        assert!(Source::parse("silence", Some(440.0), None, None).expect_err("refused").contains("`hz` doesn't apply"));
        assert!(Source::parse("noise", None, None, None).expect_err("refused").contains("off, silence, tone or file"));
    }

    #[test]
    fn a_play_has_defaults_and_ranges() {
        assert_eq!(Play::parse(None, None, None), Ok(Play { looped: true, delay_ms: 0, duration_ms: None }));
        assert_eq!(Play::parse(Some(false), Some(250), Some(1)), Ok(Play { looped: false, delay_ms: 250, duration_ms: Some(1) }));
        assert!(Play::parse(None, Some(60_001), None).expect_err("refused").contains("delay_ms"));
        assert!(Play::parse(None, None, Some(0)).expect_err("refused").contains("duration_ms"));
        assert!(Play::parse(None, None, Some(3_600_001)).expect_err("refused").contains("duration_ms"));
    }

    #[test]
    fn describe_names_what_the_source_has() {
        assert_eq!(Source::Tone { hz: 660.0, gain: 0.5 }.describe(), json!({"source": "tone", "hz": 660.0, "gain": 0.5, "path": null}));
        assert_eq!(Source::Silence.describe(), json!({"source": "silence", "hz": null, "gain": null, "path": null}));
    }

    #[test]
    fn the_console_words_come_back_as_the_same_source() {
        let play = Play { looped: false, delay_ms: 20, duration_ms: Some(1500) };
        let path = std::env::temp_dir().join("a b\t100%\u{a0}é.wav");
        for source in [Source::Off, Source::Silence, Source::Tone { hz: 440.5, gain: 0.25 }, Source::File { path, gain: 2.0 }] {
            let line = source.console(play).expect("words");
            let words: Vec<&str> = line.split_whitespace().collect();
            let (back, how) = parse_console(&words).expect("parsed");
            assert_eq!(back, source, "{line}");
            assert_eq!(how, if source == Source::Off { Play::default() } else { play }, "{line}");
        }
        for (words, why) in [
            (&["tone", "hz"][..], "isn't key=value"),
            (&["tone", "hz=x"], "must be a number"),
            (&["tone", "loop=yes"], "whole number"),
            (&["tone", "volume=1"], "unknown key"),
            (&["file", "path=/a%2"], "two hex digits"),
            (&["file", "path=/a%FF"], "not UTF-8"),
            (&[], "no source"),
        ] {
            let e = parse_console(words).expect_err("refused");
            assert!(e.contains(why), "{words:?}: {e}");
        }
    }

    #[test]
    fn a_status_comes_back_from_its_lines() {
        let source = Source::File { path: std::env::temp_dir().join("a b.wav"), gain: 1.0 };
        let status = Status { source, play: Play { looped: false, ..Play::default() }, state: State::Playing, heard_ms: 1200 };
        for s in [status, Status::default()] {
            assert_eq!(Status::parse(&s.lines().expect("lines")), Ok(s));
        }
        assert!(Status::parse(&["mic: off".into()]).expect_err("short").contains("heard_ms"));
    }

    fn play(source: Source, how: Play, file: &[f32], n: usize) -> (Vec<f32>, bool) {
        let mut p = Player::new(&source, how, file.to_vec());
        let mut out = vec![9.0; n];
        p.fill(&mut out);
        (out, p.ended())
    }

    #[test]
    fn a_file_loops_or_plays_once_after_its_delay_and_for_its_duration() {
        let file = Source::File { path: "/x.wav".into(), gain: 2.0 };
        let samples = [0.1, 0.2, 0.9];
        assert_eq!(play(file.clone(), Play::default(), &samples, 5), (vec![0.2, 0.4, 1.0, 0.2, 0.4], false), "looped, clipped at 1");
        let once = Play { looped: false, ..Play::default() };
        assert_eq!(play(file.clone(), once, &samples, 5), (vec![0.2, 0.4, 1.0, 0.0, 0.0], true));
        assert!(!play(file.clone(), once, &samples, 2).1);
        // 1 ms is 48 frames.
        let late = Play { looped: true, delay_ms: 1, duration_ms: Some(1) };
        let (out, ended) = play(file.clone(), late, &samples, 97);
        assert!(out[..48].iter().all(|s| *s == 0.0) && out[48] == 0.2 && out[95] == 1.0 && out[96] == 0.0 && ended, "{out:?}");
        assert_eq!(play(file, Play::default(), &[], 2), (vec![0.0, 0.0], false), "no samples is silence");
    }

    #[test]
    fn a_tone_has_its_frequency_and_level() {
        let (out, ended) = play(Source::Tone { hz: 440.0, gain: 0.5 }, Play::default(), &[], RATE as usize);
        assert!(!ended);
        let hz = crate::wav::peak_frequency(&out, RATE).expect("a tone");
        assert!((hz - 440.0).abs() < 2.0, "{hz}");
        let peak = out.iter().fold(0f32, |m, s| m.max(s.abs()));
        assert!((peak - 0.5).abs() < 0.001, "{peak}");
        assert_eq!(play(Source::Silence, Play::default(), &[], 3).0, [0.0; 3]);
    }

    #[test]
    fn a_wav_becomes_mono_at_48k_with_its_tone_kept() {
        // One second of stereo 660 Hz at 44.1 kHz.
        let wav = crate::wav::encode_s16(44_100, 2, &crate::wav::tone_s16(660.0, 44_100, 2, 1.0, 0.5));
        let samples = samples(&wav).expect("samples");
        assert!((samples.len() as i64 - 48_000).abs() <= 2, "{} frames", samples.len());
        let hz = crate::wav::peak_frequency(&samples, RATE).expect("a tone");
        assert!((hz - 660.0).abs() < 2.0, "{hz}");
        assert!(super::samples(&crate::wav::encode_s16(48_000, 1, &[])).expect_err("refused").contains("no samples"));
        assert!(super::samples(b"not a wav").is_err());
        let dir = crate::scratch::Scratch::new("simee-mic-read");
        std::fs::create_dir_all(&dir).expect("dir");
        assert!(read_file(&dir).expect_err("a directory").contains("not a regular file"));
        assert!(read_file(&dir.join("none.wav")).expect_err("missing").contains("none.wav"));
    }
}
