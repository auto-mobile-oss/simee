//! The audio tap of a take (#1057; design: docs/design/record-playback.md, "Ownership" and "The
//! files"): an [`AudioSource`] (an iOS device's own `sim-audio` stream tap, an Android device's
//! emu tee (#1058), a fake in tests) read
//! on a thread of its own into `audio/` by `sim_recording::recording::audio::Writer`.
//!
//! The recorder starts its **own** tap, independent of `audio_capture_*` (which belong to their
//! caller): two taps of one device both capture (measured on the host, #1057). The tap waits for
//! the device's first audio client for as long as the take runs, so an idle device doesn't hold
//! `record_start` up: the audio track begins at its first buffer, whose time says so.

use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use sim_audio::stream::{Buffer, Item, Status};
use sim_core::platform::Platform;
use sim_recording::recording::audio::{Summary, Writer};
use sim_recording::recording::files::Sealed;

/// One running audio source of a device.
pub struct AudioSource {
    /// The next buffer, or an iOS tap's rebuild mark (#3144: a recording passes over it) or status
    /// (#4103: a recording warns of it); `None` at the end of the source. Blocks until one comes.
    pub next: Box<dyn FnMut() -> Result<Option<Item>, String> + Send>,
    /// Ends the source, so that `next` ends.
    pub stop: Box<dyn FnOnce() + Send>,
}

/// What starts a device's audio source (by its id and platform) when a recording asks for audio.
/// An error refuses the `record_start`.
pub type AudioSources = dyn Fn(&str, Platform) -> Result<AudioSource, String> + Send + Sync;

/// How long a stopping helper has to write its end record before it is killed.
#[cfg(target_os = "macos")]
const STOP_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// The host's sources: an iOS device's stream tap, an Android device's emu tee (#1058).
pub fn host_sources(device: &str, platform: Platform) -> Result<AudioSource, String> {
    match platform {
        Platform::Ios => ios_source(device),
        Platform::Android => android_source(device),
    }
}

/// How often an Android tee's ring is read while it has nothing new (emu writes one record per
/// guest period, about 10 ms).
const TEE_POLL: Duration = Duration::from_millis(10);

/// An Android device's audio: a hold on its emu's tee, named for this process and take so two
/// takes of one device share the ring and neither ends the other's.
fn android_source(device: &str) -> Result<AudioSource, String> {
    static TAKES: AtomicU64 = AtomicU64::new(0);
    let holder = format!("rec-{}-{}", std::process::id(), TAKES.fetch_add(1, Ordering::Relaxed));
    let android = sim_android::Android::from_env();
    let tee = android.device(device)?.audio_tee(&holder)?;
    Ok(tee_source(tee, TEE_POLL))
}

/// A tee as a source: each record as a buffer, reading again every `poll` while there is nothing
/// new. The stop lets go of the hold; `next` then gives what was written before it and ends.
pub(crate) fn tee_source(tee: sim_android::audio::AudioTee, poll: Duration) -> AudioSource {
    let (mut reader, hold) = tee.into_parts();
    let stopped = Arc::new(AtomicBool::new(false));
    let stop = {
        let stopped = stopped.clone();
        // Owned by the stop: dropped uncalled (a refused take), the hold lets go on drop.
        move || {
            stopped.store(true, Ordering::Release);
            let _ = hold.release();
        }
    };
    let next = move || loop {
        // Read first: what the guest played before the stop still lands.
        let done = stopped.load(Ordering::Acquire);
        match reader.read_next() {
            Ok(Some(r)) => {
                return Ok(Some(Item::Buffer(Buffer {
                    t_mono_ns: r.t_mono_ns,
                    sample_rate: r.rate,
                    pcm: r.pcm,
                    discontinuity: r.discontinuity,
                })));
            }
            Ok(None) if done => return Ok(None),
            Ok(None) => std::thread::sleep(poll),
            Err(e) => return Err(format!("audio tee: {e}")),
        }
    };
    AudioSource { next: Box::new(next), stop: Box::new(stop) }
}

#[cfg(target_os = "macos")]
fn ios_source(udid: &str) -> Result<AudioSource, String> {
    let pid = sim_coresim::procs::launchd_sim(udid).ok_or_else(|| format!("no launchd_sim for {udid}; is the device booted?"))?;
    let (mut reader, stop) = sim_audio::start_stream(pid, false)?;
    Ok(AudioSource { next: Box::new(move || reader.next_item()), stop: Box::new(move || stop.stop(STOP_GRACE)) })
}

#[cfg(not(target_os = "macos"))]
fn ios_source(_: &str) -> Result<AudioSource, String> {
    sim_audio::available()?;
    Err("unsupported: an iOS device's audio is tapped only on macOS".into())
}

/// A take that asked for audio and has no `audio/`, so nobody looks for the track or blames the tap.
const NO_SOUND: &str = "no app played a sound while it recorded, so there is no audio track";

/// What a finished tap left.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Ended {
    /// The rate and what was written, when a buffer ever came.
    pub track: Option<(u32, Summary)>,
    /// Why it ended early.
    pub error: Option<String>,
    /// What went wrong while it went on: dropped audio, a tap that couldn't be rebuilt, silence that
    /// looks like a missing permission (#4103).
    pub warnings: Vec<String>,
}

/// A source being read into `audio/`.
pub(super) struct AudioTap {
    stop: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    thread: Mutex<Option<JoinHandle<Ended>>>,
}

impl AudioTap {
    /// Reads `source` into `<take_dir>/audio/` on its own thread; `first` hears the rate when the
    /// first buffer has made the directory, `seal` of the segments as they close.
    pub fn start(
        source: AudioSource,
        take_dir: PathBuf,
        origin_mono_ns: u64,
        first: impl FnOnce(u32) + Send + 'static,
        seal: impl Fn(Vec<Sealed>) -> io::Result<()> + Send + 'static,
    ) -> Result<AudioTap, String> {
        let AudioSource { mut next, stop } = source;
        let thread = std::thread::Builder::new()
            .name("simee-record-audio".into())
            .spawn(move || read(&mut next, &take_dir, origin_mono_ns, first, seal))
            .map_err(|e| format!("audio thread: {e}"))?;
        Ok(AudioTap { stop: Mutex::new(Some(stop)), thread: Mutex::new(Some(thread)) })
    }

    /// Ends the source and waits for the files to close.
    pub fn finish(&self) -> Ended {
        if let Some(stop) = self.stop.lock().unwrap_or_else(|p| p.into_inner()).take() {
            stop();
        }
        let thread = self.thread.lock().unwrap_or_else(|p| p.into_inner()).take();
        thread.map_or_else(Ended::default, |t| {
            t.join().unwrap_or_else(|_| Ended { error: Some("the audio thread panicked".into()), ..Ended::default() })
        })
    }
}

fn read(
    next: &mut dyn FnMut() -> Result<Option<Item>, String>,
    take_dir: &std::path::Path,
    origin_mono_ns: u64,
    first: impl FnOnce(u32),
    seal: impl Fn(Vec<Sealed>) -> io::Result<()>,
) -> Ended {
    let mut writer: Option<Writer> = None;
    // The manifest's rate is the first; the index says each segment's.
    let mut first_rate = 0;
    let mut first = Some(first);
    let mut warnings = Vec::new();
    // A suspected missing permission, until a sample other than zero proves it wrong.
    let mut silent = None;
    let mut dropped = 0u32;
    // The first segment that couldn't be sealed: the audio goes on, and is sealed at the stop.
    let mut unsealed = None;
    let error = loop {
        let buffer = match next() {
            Ok(Some(Item::Buffer(b))) => b,
            // A rebuild mark has no samples: the rebuilt tap's first buffer is the discontinuity
            // the writer needs.
            Ok(Some(Item::RebuildBegan { .. })) => continue,
            // Many short drops are one warning with their sum.
            Ok(Some(Item::Status { status: Status::Dropped { frames }, .. })) => {
                dropped = dropped.saturating_add(frames);
                continue;
            }
            Ok(Some(Item::Status { status, .. })) => {
                let message = status.message(sim_camera::tcc::responsible().map(|r| r.label()).as_deref());
                if matches!(status, Status::SilentWhilePlaying { .. }) {
                    silent = Some(message);
                } else {
                    warnings.push(message);
                }
                continue;
            }
            Ok(None) => break None,
            Err(e) => break Some(e),
        };
        if silent.is_some() && buffer.pcm.iter().any(|&v| v != 0) {
            silent = None;
        }
        let w = match writer.as_mut() {
            Some(w) => w,
            None => match Writer::create(take_dir, origin_mono_ns, buffer.sample_rate) {
                Ok(w) => {
                    first_rate = buffer.sample_rate;
                    if let Some(first) = first.take() {
                        first(buffer.sample_rate);
                    }
                    writer.insert(w)
                }
                Err(e) => break Some(format!("audio/: {e}")),
            },
        };
        // A tap rebuilt at another rate starts a segment of its own (each index line has its rate).
        if let Err(e) = w.push(buffer.t_mono_ns, buffer.sample_rate, &buffer.pcm, buffer.discontinuity) {
            break Some(format!("audio/: {e}"));
        }
        let closed = w.take_closed();
        if !closed.is_empty()
            && let Err(e) = seal(closed)
        {
            unsealed.get_or_insert(format!("no copy of the sound while it recorded: files.jsonl: {e}"));
        }
    };
    warnings.extend(unsealed);
    warnings.extend(silent);
    if dropped > 0 {
        warnings.push(Status::Dropped { frames: dropped }.message(None));
    }
    // An error still closes what was written: the index then names every whole segment.
    let mut ended = Ended { track: None, error, warnings };
    if writer.is_none() && ended.error.is_none() && ended.warnings.is_empty() {
        ended.warnings.push(NO_SOUND.into());
    }
    if let Some(w) = writer {
        let rate = first_rate;
        match w.finish() {
            Ok(summary) => ended.track = Some((rate, summary)),
            Err(e) => {
                ended.error.get_or_insert(format!("audio/: {e}"));
            }
        }
    }
    ended
}
