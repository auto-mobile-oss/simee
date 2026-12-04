//! The audio tap of a take (#1057; design: docs/design/record-playback.md, "Ownership" and "The
//! files"): an [`AudioSource`] (an iOS device's own `sim-audio` stream tap, a fake in tests) read
//! on a thread of its own into `audio/` by `sim_core::recording::audio::Writer`.
//!
//! The recorder starts its **own** tap, independent of `audio_capture_*` (which belong to their
//! caller): two taps of one device both capture (measured on the host, #1057). The tap waits for
//! the device's first audio client for as long as the take runs, so an idle device doesn't hold
//! `record_start` up: the audio track begins at its first buffer, whose time says so.

use std::path::PathBuf;
use std::sync::Mutex;
use std::thread::JoinHandle;

use sim_audio::stream::Buffer;
use sim_core::platform::Platform;
use sim_core::recording::audio::{Summary, Writer};

/// One running audio source of a device.
pub struct AudioSource {
    /// The next buffer; `None` at the end of the source. Blocks until one comes.
    pub next: Box<dyn FnMut() -> Result<Option<Buffer>, String> + Send>,
    /// Ends the source, so that `next` ends.
    pub stop: Box<dyn FnOnce() + Send>,
}

/// What starts a device's audio source (by its id and platform) when a recording asks for audio.
/// An error refuses the `record_start`.
pub type AudioSources = dyn Fn(&str, Platform) -> Result<AudioSource, String> + Send + Sync;

/// How long a stopping helper has to write its end record before it is killed.
#[cfg(target_os = "macos")]
const STOP_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// The host's sources: an iOS device's stream tap; Android's is #1058.
pub(crate) fn host_sources(udid: &str, platform: Platform) -> Result<AudioSource, String> {
    match platform {
        Platform::Ios => ios_source(udid),
        _ => Err(format!("unsupported: audio of a {platform:?} device isn't recorded yet (#1058); record without audio")),
    }
}

#[cfg(target_os = "macos")]
fn ios_source(udid: &str) -> Result<AudioSource, String> {
    let pid = sim_coresim::procs::launchd_sim(udid).ok_or_else(|| format!("no launchd_sim for {udid}; is the device booted?"))?;
    let (mut reader, stop) = sim_audio::start_stream(pid, false)?;
    Ok(AudioSource { next: Box::new(move || reader.next_buffer()), stop: Box::new(move || stop.stop(STOP_GRACE)) })
}

#[cfg(not(target_os = "macos"))]
fn ios_source(_: &str) -> Result<AudioSource, String> {
    sim_audio::available()?;
    Err("unsupported: an iOS device's audio is tapped only on macOS".into())
}

/// What a finished tap left.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Ended {
    /// The rate and what was written, when a buffer ever came.
    pub track: Option<(u32, Summary)>,
    /// Why it ended early.
    pub error: Option<String>,
}

/// A source being read into `audio/`.
pub(super) struct AudioTap {
    stop: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    thread: Mutex<Option<JoinHandle<Ended>>>,
}

impl AudioTap {
    /// Reads `source` into `<take_dir>/audio/` on its own thread; `first` hears the rate when the
    /// first buffer has made the directory.
    pub fn start(
        source: AudioSource,
        take_dir: PathBuf,
        origin_mono_ns: u64,
        first: impl FnOnce(u32) + Send + 'static,
    ) -> Result<AudioTap, String> {
        let AudioSource { mut next, stop } = source;
        let thread = std::thread::Builder::new()
            .name("simee-record-audio".into())
            .spawn(move || read(&mut next, &take_dir, origin_mono_ns, first))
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
            t.join().unwrap_or_else(|_| Ended { track: None, error: Some("the audio thread panicked".into()) })
        })
    }
}

fn read(
    next: &mut dyn FnMut() -> Result<Option<Buffer>, String>,
    take_dir: &std::path::Path,
    origin_mono_ns: u64,
    first: impl FnOnce(u32),
) -> Ended {
    let mut writer: Option<Writer> = None;
    // The manifest's rate is the first; the index says each segment's.
    let mut first_rate = 0;
    let mut first = Some(first);
    let error = loop {
        let buffer = match next() {
            Ok(Some(b)) => b,
            Ok(None) => break None,
            Err(e) => break Some(e),
        };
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
    };
    // An error still closes what was written: the index then names every whole segment.
    let mut ended = Ended { track: None, error };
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
