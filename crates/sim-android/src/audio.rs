//! A running device's audio, over adb: the media stream's volume (the guest's VolumeCtrl, `cmd
//! media_session volume` or on older images `media volume`, as root where the shell's is refused)
//! and mute (`cmd audio adj-mute` from API 35, the index to 0 and back before), and what
//! `dumpsys audio` says about every stream, the ringer and audio focus.
//!
//! The media stream (`STREAM_MUSIC`) is the one apps play through, so it is the one these act on.
//! The guest's audio leaves through emu's sound card, which plays on the host's default output only
//! when the device was booted with `audio` (and otherwise stays silent on the host).
//!
//! emu's console also copies what the guest plays: `audio capture` to a WAV, and `audio tee` to a
//! ring of stamped buffers that a recording reads ([`AudioTee`], #1058).

use crate::apps::{Adb, failure};

/// A stream whose volume can be set: its `AudioManager.STREAM_*` code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VolumeStream {
    Ring = 2,
    Music = 3,
    Alarm = 4,
}

impl VolumeStream {
    fn name(self) -> &'static str {
        match self {
            VolumeStream::Music => "media",
            VolumeStream::Ring => "ring",
            VolumeStream::Alarm => "alarm",
        }
    }
}

/// Where a mute before API 35 keeps the media index it replaced, in the guest (so it lasts across
/// simee processes and goes with the device).
const KEPT_INDEX: &str = "/data/local/tmp/simee-media-mute";

/// One stream's volume, as `dumpsys audio` reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stream {
    /// The stream's name without its prefix, lower case: `music`, `ring`, `voice_call`.
    pub name: String,
    pub muted: bool,
    /// The index the stream plays at now (its device's), `None` when the dump doesn't say.
    pub volume: Option<u32>,
    pub min: u32,
    /// `None` when the dump has no `Max:` line.
    pub max: Option<u32>,
    /// The output devices it plays on now (`speaker`).
    pub devices: Vec<String>,
}

/// One entry of the audio focus stack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Focus {
    pub package: String,
    pub uid: Option<u32>,
    /// What it asked for: `GAIN`, `GAIN_TRANSIENT`, …
    pub gain: String,
    pub client: String,
}

/// What `dumpsys audio` says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub streams: Vec<Stream>,
    /// The ringer mode the user sees (`- mode (external)`): `NORMAL`, `VIBRATE`, `SILENT`.
    pub ringer_mode: Option<String>,
    /// The focus stack, bottom first: the last entry holds focus.
    pub focus: Vec<Focus>,
}

impl State {
    pub fn stream(&self, name: &str) -> Option<&Stream> {
        self.streams.iter().find(|s| s.name == name)
    }
}

/// A stream's volume index and range, as VolumeCtrl reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Volume {
    pub index: u32,
    pub min: u32,
    pub max: u32,
}

impl Volume {
    /// The index as a level from 0 to 100 over the stream's range (`audio_volume`'s scale).
    pub fn level(&self) -> u8 {
        level(self.index, self.min, self.max)
    }
}

/// `index` in `min..=max` as 0 to 100, rounded.
pub fn level(index: u32, min: u32, max: u32) -> u8 {
    let span = max.saturating_sub(min);
    if span == 0 {
        return 0;
    }
    let at = index.clamp(min, max) - min;
    ((u64::from(at) * 100 + u64::from(span) / 2) / u64::from(span)) as u8
}

/// The index in `min..=max` nearest `level` (0 to 100; more is 100).
pub fn index_for(level: u8, min: u32, max: u32) -> u32 {
    let span = u64::from(max.saturating_sub(min));
    min + ((u64::from(level.min(100)) * span + 50) / 100) as u32
}

impl Adb {
    /// The media stream's volume.
    pub fn media_volume(&self) -> Result<Volume, String> {
        self.stream_volume(VolumeStream::Music)
    }

    fn stream_volume(&self, stream: VolumeStream) -> Result<Volume, String> {
        self.volume_ctrl(&format!("--stream {} --get", stream as u8))
    }

    /// Sets `stream`'s volume to `level` (0 to 100, more is 100) of its range.
    pub fn set_stream_volume(&self, stream: VolumeStream, level: u8) -> Result<Volume, String> {
        if stream == VolumeStream::Music {
            return self.set_media_volume(level);
        }
        let now = self.stream_volume(stream)?;
        self.set_index(stream, index_for(level, now.min, now.max))
    }

    /// Sets the media stream's volume to `level` (0 to 100, more is 100) of its range; returns the
    /// volume it then has.
    ///
    /// A set also forgets the index a pre-API-35 mute kept: the unmute would otherwise restore it
    /// over the level just set.
    pub fn set_media_volume(&self, level: u8) -> Result<Volume, String> {
        let now = self.media_volume()?;
        let volume = self.set_media_index(index_for(level, now.min, now.max))?;
        self.shell(&format!("rm -f {KEPT_INDEX}"), self.deadlines.query)?;
        Ok(volume)
    }

    fn set_media_index(&self, index: u32) -> Result<Volume, String> {
        self.set_index(VolumeStream::Music, index)
    }

    /// Sets a stream's index, as the shell, then as root when the shell's set didn't
    /// apply: Android 14's AudioService refuses the shell's VolumeCtrl (it checks the app op
    /// AUDIO_MEDIA_VOLUME for the package `com.android.server.media` on the shell's uid, which
    /// fails, logs a SecurityException and changes nothing), and root's goes through.
    fn set_index(&self, stream: VolumeStream, index: u32) -> Result<Volume, String> {
        let args = format!("--stream {} --set {index} --get", stream as u8);
        let after = self.volume_ctrl(&args)?;
        if after.index == index {
            return Ok(after);
        }
        let (_, text) = self.run(&["shell", &format!("su 0 cmd media_session volume {args}")], self.deadlines.query)?;
        let rooted = parse_volume(&text);
        if let Some(v) = rooted.filter(|v| v.index == index) {
            return Ok(v);
        }
        let why = if rooted.is_none() {
            " (Android 14 refuses the shell's volume command, and this image has no root shell to set it from)"
        } else {
            " (a fixed-volume device, or a cap on the stream)"
        };
        Err(format!(
            "the {} volume didn't change: asked for index {index} of {}..{}, it is {}{why}",
            stream.name(),
            after.min,
            after.max,
            after.index
        ))
    }

    /// Mutes (or unmutes) the media stream, then reads back whether it is muted.
    ///
    /// API 35 and later: `cmd audio adj-mute`, which keeps the volume. Earlier images have no
    /// shell command that mutes a stream, so a mute there sets the media index to 0 (AudioService
    /// mutes a stream set to 0, and unmutes it at any other index), keeping the index it replaced
    /// in the guest's `/data/local/tmp` for the unmute to restore; with none kept (the guest was
    /// muted some other way) the unmute restores the middle of the range.
    pub fn set_media_mute(&self, on: bool) -> Result<bool, String> {
        // `cmd audio` on API 33 and 34 prints nothing and exits 0 for a command it doesn't know, and
        // earlier images have no such shell command, so only API 35 on is sent the command.
        if self.api_level()? < 35 {
            return self.set_media_mute_by_index(on);
        }
        // 3 is `STREAM_MUSIC`.
        let command = format!("cmd audio {} 3", if on { "adj-mute" } else { "adj-unmute" });
        let (ok, text) = self.run(&["shell", &command], self.deadlines.query)?;
        if text.contains("Unknown command") || text.contains("No shell command implementation") {
            return self.set_media_mute_by_index(on);
        }
        if !ok {
            return Err(failure(&command, &text));
        }
        self.media_muted(on, &command)
    }

    /// [`set_media_mute`](Self::set_media_mute) before API 35: the index to 0 and back.
    fn set_media_mute_by_index(&self, on: bool) -> Result<bool, String> {
        let state = self.audio_state()?;
        let music = state.stream("music").ok_or("`dumpsys audio` doesn't list STREAM_MUSIC")?;
        let (min, max) = (music.min, music.max.unwrap_or(music.min));
        let what = if on { "setting the media index to 0" } else { "restoring the media index" };
        if on {
            if music.muted {
                return Ok(true);
            }
            if let Some(index) = music.volume.filter(|&i| i > 0) {
                self.shell(&format!("echo {index} > {KEPT_INDEX}"), self.deadlines.query)?;
            }
            self.set_media_index(0)?;
        } else {
            if music.muted || music.volume == Some(0) {
                let kept = self.run(&["shell", &format!("cat {KEPT_INDEX}")], self.deadlines.query)?;
                let index = match kept {
                    (true, text) => text.trim().parse::<u32>().ok(),
                    (false, _) => None,
                }
                .filter(|&i| i > min && i <= max)
                .unwrap_or_else(|| index_for(50, min, max).max(min + 1));
                self.set_media_index(index)?;
            }
            self.shell(&format!("rm -f {KEPT_INDEX}"), self.deadlines.query)?;
        }
        self.media_muted(on, what)
    }

    /// Reads back whether the media stream is muted after `what` meant it to be `on`.
    fn media_muted(&self, on: bool, what: &str) -> Result<bool, String> {
        let state = self.audio_state()?;
        let muted = state.stream("music").map(|s| s.muted).ok_or("`dumpsys audio` doesn't list STREAM_MUSIC")?;
        if muted != on {
            return Err(format!("`{what}` ran, but the media stream is still {}", if muted { "muted" } else { "not muted" }));
        }
        Ok(muted)
    }

    /// What `dumpsys audio` says about the streams, the ringer and focus.
    pub fn audio_state(&self) -> Result<State, String> {
        let out = self.shell("dumpsys audio", self.deadlines.query)?;
        let state = parse_dumpsys(&out);
        if state.streams.is_empty() {
            return Err(failure("dumpsys audio", "no stream volumes in its output"));
        }
        if state.stream("music").is_some_and(|m| m.max.is_none()) {
            return Err(failure("dumpsys audio", "STREAM_MUSIC has no `Max:` line"));
        }
        Ok(state)
    }

    /// VolumeCtrl with `args`: `cmd media_session volume` (API 30 on), else the `media` tool that
    /// older images have. Both print `[V] volume is <n> in range [<min>..<max>]` for `--get`.
    fn volume_ctrl(&self, args: &str) -> Result<Volume, String> {
        let mut last = String::new();
        for tool in ["cmd media_session volume", "media volume"] {
            let command = format!("{tool} {args}");
            let (_, text) = self.run(&["shell", &command], self.deadlines.query)?;
            if let Some(error) = text.lines().map(str::trim).find(|l| l.starts_with("Error:")) {
                return Err(format!("{command} failed: {error}"));
            }
            if let Some(v) = parse_volume(&text) {
                return Ok(v);
            }
            last = failure(&command, &text);
        }
        Err(last)
    }
}

/// The tap's state, as emu's console `audio capture stop|status` reports it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TapStatus {
    pub running: bool,
    /// `48000 Hz 2 ch s16`; `None` until the guest has played something.
    pub format: Option<String>,
    pub captured_frames: u64,
    pub dropped_frames: u64,
    /// Why the writer stopped early (a full disk).
    pub error: Option<String>,
}

/// Parses the console's capture report (its lines, without the `OK`).
pub fn parse_tap_status(lines: &[String]) -> TapStatus {
    let mut s = TapStatus::default();
    for line in lines {
        let Some((key, value)) = line.split_once(':') else { continue };
        let value = value.trim();
        match key.trim() {
            "capture" => s.running = value == "running",
            "format" if !value.starts_with("unknown") => s.format = Some(value.to_owned()),
            "frames captured" => s.captured_frames = value.parse().unwrap_or(0),
            "frames dropped" => s.dropped_frames = value.parse().unwrap_or(0),
            "error" => s.error = Some(value.to_owned()),
            _ => {}
        }
    }
    s
}

/// Where a capture's file is and whether the caller asked for it (kept) or simee chose it
/// (removed once measured). Kept in `<avd>/simee/audio-capture` while a capture runs, so the stop
/// can come from another simee process than the start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureFile {
    pub path: std::path::PathBuf,
    pub keep: bool,
}

/// A stopped capture: what emu says and what the file holds.
#[derive(Clone, Debug, PartialEq)]
pub struct Captured {
    pub tap: TapStatus,
    pub file: CaptureFile,
    pub stats: sim_core::wav::Stats,
    pub sample_rate: u32,
    pub channels: u16,
    /// The strongest tone's frequency, `None` for silence.
    pub peak_hz: Option<f64>,
}

/// The prefix of an Android capture's id; the rest is the AVD's name.
pub const CAPTURE_ID_PREFIX: &str = "android-";

const CAPTURE_RECORD: &str = "audio-capture";

/// The most of a capture's file that is read and measured (60 s of 48 kHz stereo s16 is
/// 11.5 MB, so this is about 87 s): a longer capture is measured over its first stretch.
const MAX_ANALYZED_BYTES: u64 = 16 << 20;

/// The first `cap` bytes of a file.
fn read_capped(path: &std::path::Path, cap: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?.take(cap).read_to_end(&mut bytes)?;
    Ok(bytes)
}

impl crate::Device {
    /// Starts capturing what the guest plays (emu's `audio capture start`, a WAV) into `path`
    /// (absolute; it must not exist as a directory, and no whitespace: the console splits on it),
    /// or into a file in the device's state directory that the stop measures and removes. Returns
    /// the capture's id (`android-<avd>`: one capture per device, as emu has one tap).
    pub fn audio_capture_start(&self, path: Option<&std::path::Path>) -> Result<(String, CaptureFile), String> {
        let port = self.running_simee("audio capture")?.console_port;
        let dir = self.state_dir().ok_or_else(|| format!("{}: its config can't be read", self.info.name))?;
        let file = match path {
            Some(p) if !p.is_absolute() => return Err(format!("{}: the capture path must be absolute", p.display())),
            Some(p) => CaptureFile { path: p.to_path_buf(), keep: true },
            None => CaptureFile { path: dir.join(format!("capture-{}.wav", std::process::id())), keep: false },
        };
        let text = file.path.to_str().ok_or_else(|| format!("{}: not UTF-8", file.path.display()))?;
        if text.chars().any(char::is_whitespace) {
            return Err(format!("`{text}`: the capture path can't have whitespace (emu's console splits on it)"));
        }
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let record = dir.join(CAPTURE_RECORD);
        if file.keep {
            // emu creates the file exclusively; say so before the console does.
            if file.path.symlink_metadata().is_ok() {
                return Err(format!("{}: already exists; a capture never overwrites a file", file.path.display()));
            }
        } else if !record.exists() {
            // A stale file of simee's own (a reused pid) would make emu's exclusive create fail.
            let _ = std::fs::remove_file(&file.path);
        }
        crate::console::send(port, &[format!("audio capture start {text} wav")]).map_err(|e| {
            if e.contains("already capturing") {
                format!("{} is already capturing: stop that capture first ({e})", self.info.name)
            } else {
                e
            }
        })?;
        let body = format!("{}\n{}\n", text, if file.keep { "keep" } else { "remove" });
        if let Err(e) = std::fs::write(&record, body) {
            let _ = crate::console::send(port, &["audio capture stop".to_owned()]);
            return Err(format!("{}: {e}", record.display()));
        }
        Ok((format!("{CAPTURE_ID_PREFIX}{}", self.info.name), file))
    }

    /// Stops the device's capture and measures the file: frames, duration, RMS, peak, dBFS and
    /// the strongest tone. A file simee chose is removed afterwards.
    pub fn audio_capture_stop(&self) -> Result<Captured, String> {
        let port = self.running_simee("audio capture")?.console_port;
        let dir = self.state_dir().ok_or_else(|| format!("{}: its config can't be read", self.info.name))?;
        let record = dir.join(CAPTURE_RECORD);
        let lines = crate::console::send(port, &["audio capture stop".to_owned()]).map_err(|e| {
            if e.contains("no capture is running") { format!("{} has no capture running ({e})", self.info.name) } else { e }
        })?;
        let tap = parse_tap_status(&lines);
        let kept = std::fs::read_to_string(&record).unwrap_or_default();
        let _ = std::fs::remove_file(&record);
        let mut kept = kept.lines();
        let Some(path) = kept.next().filter(|p| !p.is_empty()) else {
            // No record: still remove the file simee would have chosen for this process.
            let _ = std::fs::remove_file(dir.join(format!("capture-{}.wav", std::process::id())));
            return Err("the capture's record is gone: was it started by simee?".into());
        };
        let file = CaptureFile { path: path.into(), keep: kept.next() != Some("remove") };
        let bytes = read_capped(&file.path, MAX_ANALYZED_BYTES).map_err(|e| format!("{}: {e}", file.path.display()));
        if !file.keep {
            let _ = std::fs::remove_file(&file.path);
        }
        let pcm = sim_core::wav::parse(&bytes?).map_err(|e| format!("{}: {e}", file.path.display()))?;
        Ok(Captured {
            stats: pcm.stats(),
            sample_rate: pcm.rate,
            channels: pcm.channels,
            peak_hz: sim_core::wav::peak_frequency(&pcm.mono(), pcm.rate),
            tap,
            file,
        })
    }
}

/// VolumeCtrl's `[V] volume is 5 in range [0..25]`.
pub fn parse_volume(text: &str) -> Option<Volume> {
    let line = text.lines().find_map(|l| l.split_once("volume is ").map(|(_, rest)| rest))?;
    let (index, range) = line.split_once(" in range [")?;
    let (min, max) = range.trim_end().trim_end_matches(']').split_once("..")?;
    Some(Volume { index: index.trim().parse().ok()?, min: min.trim().parse().ok()?, max: max.trim().parse().ok()? })
}

/// The leading number of `s` (`Min: 1 (no permission: 0)`'s `1`).
fn number(s: &str) -> Option<u32> {
    let s = s.trim();
    let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    s[..end].parse().ok()
}

/// `dumpsys audio`'s stream volumes, ringer mode and focus stack. Its layout is AudioService's
/// (API 24 to 36 print the same lines): a `Stream volumes (device: index)` section of `- STREAM_X:`
/// blocks, `- mode (external) = …` under `Ringer mode:`, and the focus stack under `Audio Focus
/// stack entries`, one ` -- `-separated line per entry.
pub fn parse_dumpsys(text: &str) -> State {
    let mut state = State::default();
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if trimmed.starts_with("Stream volumes (device: index)") {
            state.streams = parse_streams(&mut lines);
        } else if trimmed.starts_with("Audio Focus stack entries") {
            while let Some(entry) = lines.next_if(|l| !l.trim().is_empty()) {
                if let Some(f) = parse_focus(entry) {
                    state.focus.push(f);
                }
            }
        } else if let Some(mode) = trimmed.strip_prefix("- mode (external) =") {
            state.ringer_mode.get_or_insert_with(|| mode.trim().to_owned());
        }
    }
    state
}

/// The `- STREAM_X:` blocks, up to the first line that is neither one of them nor inside one.
fn parse_streams<'a>(lines: &mut std::iter::Peekable<impl Iterator<Item = &'a str>>) -> Vec<Stream> {
    let mut streams: Vec<Stream> = Vec::new();
    // Each stream's index per device (`Current:`), for a dump without `streamVolume:`.
    let mut current: Vec<(String, u32)> = Vec::new();
    let finish = |streams: &mut Vec<Stream>, current: &mut Vec<(String, u32)>| {
        if let Some(s) = streams.last_mut().filter(|s| s.volume.is_none()) {
            s.volume = current.iter().find(|(d, _)| s.devices.contains(d)).map(|(_, i)| *i);
        }
        current.clear();
    };
    while let Some(line) = lines.next_if(|l| l.trim().is_empty() || l.starts_with(' ') || l.starts_with("- STREAM_")) {
        let t = line.trim();
        if let Some(name) = t.strip_prefix("- STREAM_").and_then(|n| n.strip_suffix(':')) {
            // Newer images print `STREAM_SYSTEM (aliased to: STREAM_RING):`.
            let name = name.split(' ').next().unwrap_or(name);
            finish(&mut streams, &mut current);
            streams.push(Stream { name: name.to_ascii_lowercase(), muted: false, volume: None, min: 0, max: None, devices: Vec::new() });
            continue;
        }
        let Some(s) = streams.last_mut() else { continue };
        if let Some(v) = t.strip_prefix("Muted:") {
            s.muted = v.trim() == "true";
        } else if let Some(v) = t.strip_prefix("Min:") {
            s.min = number(v).unwrap_or(0);
        } else if let Some(v) = t.strip_prefix("Max:") {
            s.max = number(v);
        } else if let Some(v) = t.strip_prefix("streamVolume:") {
            s.volume = number(v);
        } else if let Some(v) = t.strip_prefix("Current:") {
            // `2 (speaker): 5, 40000000 (default): 15`
            current = v
                .split(',')
                .filter_map(|e| {
                    let (device, index) = e.rsplit_once(':')?;
                    let name = device.split_once('(').and_then(|(_, n)| n.split_once(')')).map_or(device.trim(), |(n, _)| n);
                    Some((name.to_owned(), number(index)?))
                })
                .collect();
        } else if let Some(v) = t.strip_prefix("Devices:") {
            // `speaker(2)`, `speaker(2), bt_a2dp(80)` or, older, `speaker`.
            s.devices = v.split([',', '|']).map(|d| d.split('(').next().unwrap_or(d).trim().to_owned()).filter(|d| !d.is_empty()).collect();
        }
    }
    finish(&mut streams, &mut current);
    streams
}

/// One focus stack line: `source:… -- pack: com.example.app -- client: … -- gain: GAIN -- … -- uid: 10190 -- …`.
fn parse_focus(line: &str) -> Option<Focus> {
    let field = |key: &str| line.split(" -- ").find_map(|part| part.trim().strip_prefix(key).map(|v| v.trim().to_owned()));
    Some(Focus {
        package: field("pack:")?,
        uid: field("uid:").and_then(|u| number(&u)),
        gain: field("gain:").unwrap_or_default(),
        client: field("client:").unwrap_or_default(),
    })
}

/// emu's `audio tee` reply (its lines, without the `OK`), #1058.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TeeStatus {
    pub running: bool,
    /// The ring file in `<avd>/simee/`.
    pub path: Option<std::path::PathBuf>,
    pub holders: Vec<String>,
    pub records: u64,
    pub frames: u64,
    pub dropped_frames: u64,
    pub error: Option<String>,
}

/// Parses `audio tee start|stop|status`'s reply.
pub fn parse_tee_status(lines: &[String]) -> TeeStatus {
    let mut s = TeeStatus::default();
    for line in lines {
        let Some((key, value)) = line.split_once(':') else { continue };
        let value = value.trim();
        match key.trim() {
            "tee" => s.running = value == "running",
            "path" if !value.is_empty() => s.path = Some(value.into()),
            "holders" if value != "none" => s.holders = value.split(',').map(str::to_owned).collect(),
            "records" => s.records = value.parse().unwrap_or(0),
            "frames" => s.frames = value.parse().unwrap_or(0),
            "frames dropped" => s.dropped_frames = value.parse().unwrap_or(0),
            "error" => s.error = Some(value.to_owned()),
            _ => {}
        }
    }
    s
}

/// The ring a reply to `audio tee start` names, when the tee is running: a reply that says
/// "stopped" (its writer ended on an error) or names no ring would open a file that never advances.
fn tee_ring(lines: &[String]) -> Result<std::path::PathBuf, String> {
    let s = parse_tee_status(lines);
    if !s.running {
        return Err(match s.error {
            Some(e) => format!("emu's audio tee is stopped: {e}"),
            None => "emu's audio tee is stopped".into(),
        });
    }
    s.path.ok_or_else(|| format!("emu's `audio tee start` named no ring: {lines:?}"))
}

/// A hold on a running device's audio tee (#1058): what the guest plays from the hold on, each
/// buffer stamped with the host time (`sim_hostclock::mono_ns`) its first frame plays. Dropping
/// it lets go (emu stops the ring when its last holder does).
pub struct AudioTee {
    reader: sim_core::audio_tee::Reader<std::fs::File>,
    hold: TeeHold,
}

/// The console side of a hold: lets go once, on [`TeeHold::release`] or drop.
pub struct TeeHold {
    port: u16,
    holder: String,
    released: bool,
}

impl TeeHold {
    /// A hold of `holder` on the tee of the emu whose console is `port` (taken already).
    pub fn new(port: u16, holder: &str) -> TeeHold {
        TeeHold { port, holder: holder.to_owned(), released: false }
    }

    /// Lets go of the tee; emu's status as it was.
    pub fn release(mut self) -> Result<TeeStatus, String> {
        self.released = true;
        crate::console::send(self.port, &[format!("audio tee stop {}", self.holder)]).map(|l| parse_tee_status(&l))
    }
}

impl Drop for TeeHold {
    fn drop(&mut self) {
        if !self.released {
            let _ = crate::console::send(self.port, &[format!("audio tee stop {}", self.holder)]);
        }
    }
}

impl AudioTee {
    /// Reads the ring at `path` from its head, for `hold`.
    pub fn open(path: &std::path::Path, hold: TeeHold) -> Result<AudioTee, String> {
        let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let reader = sim_core::audio_tee::Reader::open(file).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(AudioTee { reader, hold })
    }

    /// The next buffer, or `None` when the guest has played nothing newer yet.
    pub fn read_next(&mut self) -> Result<Option<sim_core::audio_tee::Record>, String> {
        self.reader.read_next().map_err(|e| format!("audio tee: {e}"))
    }

    /// Buffers emu wrote over before they were read.
    pub fn lost(&self) -> u64 {
        self.reader.lost()
    }

    /// Splits the reader from the hold, so one thread reads while another lets go.
    pub fn into_parts(self) -> (sim_core::audio_tee::Reader<std::fs::File>, TeeHold) {
        (self.reader, self.hold)
    }
}

impl crate::Device {
    /// What the guest's microphone is fed (`audio mic status`).
    pub fn mic(&self) -> Result<sim_core::mic::Status, String> {
        self.mic_command("status")
    }

    /// Feeds the guest's microphone `source` in place of the card's own input. Needs simee's emu.
    pub fn set_mic(&self, source: &sim_core::mic::Source, play: sim_core::mic::Play) -> Result<sim_core::mic::Status, String> {
        self.mic_command(&source.console(play)?)
    }

    fn mic_command(&self, words: &str) -> Result<sim_core::mic::Status, String> {
        let port = self.running_simee("the microphone source")?.console_port;
        sim_core::mic::Status::parse(&crate::console::send(port, &[format!("audio mic {words}")])?)
    }

    /// Holds emu's audio tee as `holder` (printable, no spaces; one per reader) and opens its
    /// ring. Needs simee's emu: the stock emulator has no tee.
    pub fn audio_tee(&self, holder: &str) -> Result<AudioTee, String> {
        let port = self.running_simee("audio recording")?.console_port;
        let lines = crate::console::send(port, &[format!("audio tee start {holder}")])?;
        let hold = TeeHold::new(port, holder);
        // `hold` lets go on the way out of a refusal.
        AudioTee::open(&tee_ring(&lines)?, hold)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #1058: emu's `audio tee` reply.
    #[test]
    fn the_consoles_tee_report_parses() {
        let lines = |t: &str| t.split("\r\n").map(str::to_owned).collect::<Vec<_>>();
        let s = parse_tee_status(&lines(
            "tee: running\r\npath: /a/simee/audio-7-tee.ring\r\nholders: rec-1,rec-2\r\nrecords: 12\r\nframes: 5760\r\nframes dropped: 4",
        ));
        assert_eq!(
            s,
            TeeStatus {
                running: true,
                path: Some("/a/simee/audio-7-tee.ring".into()),
                holders: vec!["rec-1".into(), "rec-2".into()],
                records: 12,
                frames: 5760,
                dropped_frames: 4,
                error: None,
            }
        );
        let stopped = parse_tee_status(&lines("tee: stopped\r\npath: /a/x.ring\r\nholders: none\r\nerror: No space left on device"));
        assert!(!stopped.running && stopped.holders.is_empty());
        assert_eq!(stopped.error.as_deref(), Some("No space left on device"));
    }

    /// #1058: a start reply that says stopped (or names no ring) is refused, not opened.
    #[test]
    fn a_stopped_or_ringless_start_reply_is_refused() {
        let lines = |t: &str| t.split("\r\n").map(str::to_owned).collect::<Vec<_>>();
        let running = tee_ring(&lines("tee: running\r\npath: /a/simee/audio-7-tee.ring\r\nholders: rec-1"));
        assert_eq!(running, Ok("/a/simee/audio-7-tee.ring".into()));
        let stopped = tee_ring(&lines("tee: stopped\r\npath: /a/x.ring\r\nholders: rec-1\r\nerror: No space left on device"));
        assert_eq!(stopped, Err("emu's audio tee is stopped: No space left on device".into()));
        assert_eq!(tee_ring(&lines("tee: stopped\r\npath: /a/x.ring")), Err("emu's audio tee is stopped".into()));
        assert!(tee_ring(&lines("tee: running\r\nholders: rec-1")).expect_err("no path").contains("named no ring"));
    }

    /// #1058: a hold reads the ring emu writes, stamps and all; a hold already let go isn't let go twice.
    #[cfg(unix)]
    #[test]
    fn a_tee_reads_its_ring_from_the_head() {
        use sim_core::audio_tee::{DEFAULT_SLOT_LEN, DEFAULT_SLOTS, Layout, Writer};
        let dir = std::env::temp_dir().join(format!("simee-android-tee-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("audio-1-tee.ring");
        let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).expect("ring");
        let mut w = Writer::create(file, Layout { slots: DEFAULT_SLOTS, slot_len: DEFAULT_SLOT_LEN }).expect("writer");
        w.push(1, 48_000, &[9, 9]).expect("before the hold");
        // Port 0: nothing listens, so the drop's let-go fails quietly.
        let hold = TeeHold { port: 0, holder: "rec".into(), released: true };
        let mut tee = AudioTee::open(&path, hold).expect("open");
        assert_eq!(tee.read_next(), Ok(None));
        w.push(2_000, 48_000, &[1, -1, 2, -2]).expect("push");
        let r = tee.read_next().expect("read").expect("record");
        assert_eq!((r.t_mono_ns, r.rate, r.pcm), (2_000, 48_000, vec![1, -1, 2, -2]));
        assert_eq!(tee.lost(), 0);
        assert!(AudioTee::open(&dir.join("missing.ring"), TeeHold { port: 0, holder: "x".into(), released: true }).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_consoles_capture_report_parses() {
        let lines = |t: &str| t.split("\r\n").map(str::to_owned).collect::<Vec<_>>();
        let s = parse_tap_status(&lines("capture: stopped\r\nformat: 48000 Hz 2 ch s16\r\nframes captured: 1088\r\nframes dropped: 3"));
        assert_eq!(
            s,
            TapStatus { running: false, format: Some("48000 Hz 2 ch s16".into()), captured_frames: 1088, dropped_frames: 3, error: None }
        );
        let s = parse_tap_status(&lines(
            "capture: running\r\nformat: unknown (the guest hasn't played yet)\r\nframes captured: 0\r\nframes dropped: 0\r\nerror: disk full",
        ));
        assert!(s.running && s.format.is_none());
        assert_eq!(s.error.as_deref(), Some("disk full"));
    }

    #[test]
    fn levels_and_indexes_round_over_the_range() {
        assert_eq!((index_for(0, 0, 25), index_for(60, 0, 25), index_for(100, 0, 25), index_for(255, 0, 25)), (0, 15, 25, 25));
        assert_eq!((index_for(0, 1, 5), index_for(50, 1, 5), index_for(100, 1, 5)), (1, 3, 5));
        assert_eq!((level(5, 0, 25), level(15, 0, 25), level(25, 0, 25), level(3, 1, 5)), (20, 60, 100, 50));
        assert_eq!((level(9, 0, 0), level(30, 0, 25)), (0, 100), "an empty range, an index past it");
        for l in 0..=100u8 {
            let i = index_for(l, 0, 15);
            assert!(level(i, 0, 15).abs_diff(l) <= 4, "{l} → {i}");
        }
    }

    #[test]
    fn volume_ctrl_output_parses() {
        let out = "[V] will control stream=3\n[V] will get volume\n[V] Connecting to AudioService\n[V] volume is 5 in range [0..25]\n";
        assert_eq!(parse_volume(out), Some(Volume { index: 5, min: 0, max: 25 }));
        assert_eq!(parse_volume("[V] volume is 4 in range [1..5]\r\n"), Some(Volume { index: 4, min: 1, max: 5 }));
        assert_eq!(parse_volume("No shell command implementation."), None);
        assert_eq!(parse_volume("[V] volume is x in range [0..25]"), None);
    }

    /// A dump without `Min:` or `streamVolume:`, devices without their codes.
    #[test]
    fn an_older_dump_takes_the_index_of_the_device_it_plays_on() {
        let dump = "Stream volumes (device: index)\n- STREAM_MUSIC:\n   Muted: true\n   Max: 15\n   \
                    Current: 2 (speaker): 9, 40000000 (default): 15\n   Devices: speaker\n\n- STREAM_ALARM:\n   Muted: false\n   \
                    Max: 7\n   Current: 40000000 (default): 6\n   Devices: speaker\n\n- mute affected streams = 0x2f\n";
        let state = parse_dumpsys(dump);
        assert_eq!(
            state.streams[0],
            Stream { name: "music".into(), muted: true, volume: Some(9), min: 0, max: Some(15), devices: vec!["speaker".into()] }
        );
        assert_eq!(state.streams[1].volume, None, "no index for the device it plays on");
        assert_eq!(state.streams.len(), 2, "the section ends at the first line outside a stream");
        assert_eq!((state.ringer_mode, state.focus), (None, vec![]));
    }

    #[test]
    fn aliased_stream_names_are_cut_and_a_missing_max_is_kept() {
        let dump = "Stream volumes (device: index)\n- STREAM_SYSTEM (aliased to: STREAM_RING):\n   Muted: false\n   Max: 7\n   \
                    Devices: speaker\n- STREAM_MUSIC:\n   Muted: false\n   Devices: speaker\n";
        let state = parse_dumpsys(dump);
        assert_eq!(state.streams[0].name, "system");
        assert_eq!((state.streams[0].max, state.streams[1].max), (Some(7), None));
    }

    #[test]
    fn a_dump_without_streams_is_empty() {
        assert_eq!(parse_dumpsys("Can't find service: audio\n"), State::default());
    }
}
