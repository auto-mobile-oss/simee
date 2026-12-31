//! The sound of a device in a container (#210), which has no sound card: a program of simee's in it
//! (`crates/emu-container/native/SimeeAudio.java`) sends what plays, while something here listens, to the tap a virtual
//! machine's card has, and takes what apps record from the same injection. So gRPC's `streamAudio` and `injectAudio`
//! and the console's `audio` are those of a virtual machine. Nothing plays on the host.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use emu_container::launch::{AUDIO_PROGRAM, Hal};
use emu_vmm::audio::inject::Inject;
use emu_vmm::audio::mic::Mic;
use emu_vmm::audio::tap::{PcmFormat, Tap};
use emu_vmm::audio::tee::Tee;
use emu_vmm::audio::{Format, Frame, Reader, encode};

use crate::container_hal;

/// The program's messages: a kind, the length of the rest (big-endian) and the rest.
const LISTEN: u8 = 1;
const HEAR: u8 = 2;
const FEED: u8 = 3;
const PLAYED: u8 = 1;
const RECORDING: u8 = 2;
const NOTE: u8 = 3;
/// The longest it sends.
const MAX_MESSAGE: usize = 1 << 16;

const PCM: PcmFormat = PcmFormat { rate: 48_000, channels: 2, format: Format::S16 };
/// How often the program is told what changed and sent what its apps record.
const TICK: Duration = Duration::from_millis(10);
const TICK_FRAMES: usize = PCM.rate as usize / 100;
/// The most it is sent at once after this process was held up.
const MAX_BEHIND: u32 = 10;

/// What a virtual machine's sound card shares with the console and gRPC.
pub struct Audio {
    pub tap: Arc<Tap>,
    pub inject: Arc<Inject>,
    pub mic: Mic,
    pub tee: Option<Arc<Tee>>,
}

impl Audio {
    pub fn new(tee: impl FnOnce(&Arc<Tap>) -> Option<Arc<Tee>>) -> Audio {
        let (tap, inject) = (Arc::<Tap>::default(), Arc::<Inject>::default());
        Audio { tee: tee(&tap), mic: Mic::new(inject.clone()), tap, inject }
    }

    /// Serves the guest's program: its socket and itself, both in the AVD's state directory.
    pub fn serve(self: &Arc<Self>, state: &Path) -> Result<Hal> {
        let audio = self.clone();
        container_hal::serve_with(state, "audio", AUDIO_PROGRAM, move |stream, _| connect(stream, &audio))
    }
}

/// Connects one start of the program, until either end is gone.
fn connect(stream: UnixStream, audio: &Arc<Audio>) -> Result<()> {
    let recording = Arc::new(AtomicBool::new(false));
    let gone = Arc::new(AtomicBool::new(false));
    let mut from = stream.try_clone()?;
    audio.tap.set_card(true);
    {
        let (audio, recording, gone) = (audio.clone(), recording.clone(), gone.clone());
        std::thread::Builder::new().name("audio-in".into()).spawn(move || {
            while let Ok(message) = read(&mut from) {
                heard(message, &audio.tap, &recording);
            }
            gone.store(true, Ordering::Release);
        })?;
    }
    let audio = audio.clone();
    std::thread::Builder::new().name("audio-out".into()).spawn(move || {
        let mut to = stream;
        let mut feed = Feed::default();
        let mut next = Instant::now();
        while !gone.load(Ordering::Acquire) {
            let due = (next.elapsed().as_nanos() / TICK.as_nanos()).min(u128::from(MAX_BEHIND)) as usize;
            // Held up for longer: the rest is not made up for.
            next = if due == MAX_BEHIND as usize { Instant::now() } else { next + TICK * due as u32 };
            let messages = feed.step(audio.tap.is_active(), recording.load(Ordering::Acquire), &audio.inject, due * TICK_FRAMES);
            if to.write_all(&messages).is_err() {
                break;
            }
            std::thread::sleep(TICK);
        }
        let _ = to.shutdown(std::net::Shutdown::Both);
    })?;
    Ok(())
}

fn read(from: &mut impl Read) -> Result<(u8, Vec<u8>)> {
    let mut head = [0; 5];
    from.read_exact(&mut head)?;
    let length = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
    anyhow::ensure!(length <= MAX_MESSAGE, "a message of {length} bytes");
    let mut data = vec![0; length];
    from.read_exact(&mut data).context("half a message")?;
    Ok((head[0], data))
}

fn message(kind: u8, data: &[u8], out: &mut Vec<u8>) {
    out.push(kind);
    out.extend(u32::try_from(data.len()).unwrap_or(u32::MAX).to_be_bytes());
    out.extend(data);
}

fn heard((kind, data): (u8, Vec<u8>), tap: &Tap, recording: &AtomicBool) {
    match kind {
        PLAYED => {
            let long = data.len() as u64 / PCM.frame_bytes() as u64 * 1_000_000_000 / u64::from(PCM.rate);
            tap.offer_at(PCM, &data, sim_hostclock::mono_ns().saturating_sub(long));
        }
        RECORDING => recording.store(data.first().is_some_and(|on| *on != 0), Ordering::Release),
        NOTE => eprintln!("emu: audio: {}", String::from_utf8_lossy(&data).escape_debug()),
        _ => {}
    }
}

/// What the program was told, and the reader of the running injection.
#[derive(Default)]
struct Feed {
    listening: bool,
    feeding: bool,
    reader: Option<(u64, Reader)>,
}

impl Feed {
    /// The messages that are due: whether anything listens and whether anything is injected, when that changed, and
    /// while an app records the next `frames` of the injection.
    fn step(&mut self, listening: bool, recording: bool, inject: &Inject, frames: usize) -> Vec<u8> {
        let mut out = Vec::new();
        if listening != self.listening {
            self.listening = listening;
            message(LISTEN, &[u8::from(listening)], &mut out);
        }
        if inject.is_busy() != self.feeding {
            self.feeding = !self.feeding;
            message(FEED, &[u8::from(self.feeding)], &mut out);
        }
        if recording
            && frames > 0
            && let Some((generation, ring)) = inject.current()
        {
            if self.reader.as_ref().is_none_or(|(of, _)| *of != generation) {
                // As the virtual machines' card: from 20 ms queued, at most 500 ms behind.
                let rate = ring.rate().max(1) as usize;
                self.reader = Some((generation, Reader::new(PCM.rate, rate / 50, rate / 2)));
            }
            let mut pcm: Vec<Frame> = vec![[0.0; 2]; frames];
            if let Some((_, reader)) = &mut self.reader
                && reader.read(&ring, &mut pcm) > 0
            {
                let mut data = Vec::with_capacity(frames * PCM.frame_bytes());
                encode(PCM.format, usize::from(PCM.channels), &pcm, &mut data);
                message(HEAR, &data, &mut out);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_guest_is_asked_for_what_plays_only_while_something_listens() {
        let audio = Arc::new(Audio::new(|_| None));
        let (guest, host) = UnixStream::pair().expect("a pair");
        guest.set_read_timeout(Some(Duration::from_secs(20))).expect("a timeout");
        connect(host, &audio).expect("connects");
        assert!(audio.tap.has_card());
        let listener = audio.tap.subscribe(4);
        assert_eq!(read(&mut &guest).expect("a message"), (LISTEN, vec![1]));
        let mut played = Vec::new();
        message(PLAYED, &[1, 0, 2, 0], &mut played);
        (&guest).write_all(&played).expect("plays");
        assert_eq!(listener.recv_timeout(Duration::from_secs(20)).expect("heard"), (PCM, vec![1, 0, 2, 0]));
        drop(listener);
        assert_eq!(read(&mut &guest).expect("a message"), (LISTEN, vec![0]));
    }

    #[test]
    fn an_app_records_what_is_injected_and_nothing_is_taken_before_it_does() {
        let inject = Arc::new(Inject::default());
        let mut feed = Feed::default();
        assert!(feed.step(false, true, &inject, 480).is_empty(), "silence needs no message");
        let mut claim = inject.claim().expect("claim");
        claim.queue(48_000, &vec![[0.5; 2]; 4_800]);
        assert_eq!(feed.step(false, false, &inject, 480), [FEED, 0, 0, 0, 1, 1]);
        assert!(feed.step(false, false, &inject, 480).is_empty());
        assert_eq!(claim.queued(), 4_800, "it waits for an app");
        let sent = feed.step(false, true, &inject, 480);
        let (kind, data) = read(&mut sent.as_slice()).expect("a message");
        assert_eq!((kind, data.len()), (HEAR, 1_920));
        let sample = i16::from_le_bytes([data[1_000], data[1_001]]);
        assert!((16_000..=16_384).contains(&sample), "{sample}");
        assert!(claim.queued() < 4_800);
        drop(claim);
        assert_eq!(feed.step(false, true, &inject, 480), [FEED, 0, 0, 0, 1, 0]);
    }

    #[test]
    fn a_guest_cant_make_this_process_hold_much() {
        assert!(read(&mut [PLAYED, 0, 1, 0, 1].as_slice()).is_err());
        assert!(read(&mut [PLAYED, 0, 0, 0, 2, 7].as_slice()).is_err());
        let recording = AtomicBool::new(true);
        heard((RECORDING, vec![]), &Tap::default(), &recording);
        assert!(!recording.load(Ordering::Relaxed));
    }
}
