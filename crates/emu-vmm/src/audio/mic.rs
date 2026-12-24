//! What the guest's microphone hears when simee sets it (`audio mic`, #2520): a tone, a WAV file or
//! silence ([`sim_core::mic`]), fed to the card's capture through an [`Inject`] claim.
//!
//! The feeder is pulled by the guest: it keeps [`LEAD`] of the source queued and adds more only as
//! the card reads it. So a source starts at its first sample when an app first records, however
//! long after the call, and stands still while nothing records. A source that has played out
//! leaves silence until it is set to off or to another one.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sim_core::mic::{Play, Player, RATE, Source, State, Status, read_file};

use super::Frame;
use super::inject::{Claim, Inject, LEAD};

/// How often the feeder looks at the queue: a small part of [`LEAD`], so a busy host doesn't run it dry.
const TICK: Duration = Duration::from_millis(40);
/// Silence queued behind a source's last sample: the card's reader starts only with 20 ms queued,
/// so a source shorter than that (or its tail) is heard too.
const PAD: usize = RATE as usize / 20;
/// A guest that has read nothing for this long isn't recording.
const IDLE: Duration = Duration::from_millis(500);

/// The guest's microphone, as set from the console.
pub struct Mic {
    inject: Arc<Inject>,
    running: Mutex<Option<Running>>,
}

struct Running {
    source: Source,
    play: Play,
    shared: Arc<Shared>,
    thread: std::thread::JoinHandle<()>,
}

#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    ended: AtomicBool,
    /// Frames of the source the guest has read.
    heard: AtomicU64,
    /// When it last read some.
    read_at: Mutex<Option<Instant>>,
}

impl Mic {
    pub fn new(inject: Arc<Inject>) -> Mic {
        Mic { inject, running: Mutex::default() }
    }

    /// Feeds the guest `source`, played as `play`, in place of what it was fed; [`Source::Off`]
    /// gives it the card's own input again. A source that can't be read leaves the current one.
    pub fn set(&self, source: Source, play: Play) -> Result<(), String> {
        let file = match &source {
            Source::File { path, .. } => read_file(path)?,
            _ => Vec::new(),
        };
        let mut running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(old) = running.take() {
            old.shared.stop.store(true, Ordering::Release);
            old.thread.thread().unpark();
            // Ends within a tick, and gives its claim back.
            let _ = old.thread.join();
        }
        if source == Source::Off {
            return Ok(());
        }
        let claim = self.inject.claim().ok_or("a gRPC injectAudio call is feeding the microphone; end it first")?;
        let shared = Arc::new(Shared::default());
        let mut feeder = Feeder::new(claim, Player::new(&source, play, file));
        let thread = std::thread::Builder::new()
            .name("mic".into())
            .spawn({
                let shared = shared.clone();
                move || {
                    while !shared.stop.load(Ordering::Acquire) {
                        feeder.step(&shared, Instant::now());
                        std::thread::park_timeout(TICK);
                    }
                }
            })
            .map_err(|e| format!("the microphone's thread: {e}"))?;
        *running = Some(Running { source, play, shared, thread });
        Ok(())
    }

    pub fn status(&self) -> Status {
        let running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        let Some(r) = running.as_ref() else { return Status::default() };
        let read_at = *r.shared.read_at.lock().unwrap_or_else(|e| e.into_inner());
        let state = if r.shared.ended.load(Ordering::Acquire) {
            State::Ended
        } else if read_at.is_some_and(|t| t.elapsed() < IDLE) {
            State::Playing
        } else {
            State::Waiting
        };
        let heard_ms = r.shared.heard.load(Ordering::Acquire) * 1000 / u64::from(RATE);
        Status { source: r.source.clone(), play: r.play, state, heard_ms }
    }
}

/// Keeps a claim's queue topped up from a player.
struct Feeder {
    claim: Claim,
    player: Player,
    /// Frames of the source queued so far.
    queued: u64,
    /// Whether [`PAD`] went in behind the source's last frame.
    padded: bool,
}

impl Feeder {
    fn new(claim: Claim, player: Player) -> Feeder {
        Feeder { claim, player, queued: 0, padded: false }
    }

    /// Queues what the guest has read since the last step, and notes how much of the source that was.
    fn step(&mut self, shared: &Shared, now: Instant) {
        let waiting = self.claim.queued();
        let pad = if self.padded { PAD } else { 0 };
        let heard = self.queued.saturating_sub(waiting.saturating_sub(pad) as u64);
        if heard > shared.heard.swap(heard, Ordering::AcqRel) {
            *shared.read_at.lock().unwrap_or_else(|e| e.into_inner()) = Some(now);
        }
        if self.padded {
            shared.ended.store(heard == self.queued, Ordering::Release);
            return;
        }
        let lead = (LEAD.as_millis() as usize * RATE as usize) / 1000;
        let mut frames: Vec<Frame> = Vec::with_capacity(lead);
        while waiting + frames.len() < lead && !self.player.ended() {
            let mut one = [0.0];
            self.player.fill(&mut one);
            frames.push([one[0]; 2]);
        }
        self.queued += frames.len() as u64;
        if self.player.ended() {
            self.padded = true;
            frames.resize(frames.len() + PAD, [0.0; 2]);
        }
        self.claim.queue(RATE, &frames);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::Reader;

    fn guest(inject: &Inject) -> impl FnMut(usize) -> Vec<f32> + use<> {
        let (_, ring) = inject.current().expect("a feed");
        let mut reader = Reader::new(RATE, RATE as usize / 50, RATE as usize / 2);
        move |n| {
            let mut out = vec![[9.0; 2]; n];
            reader.read(&ring, &mut out);
            out.iter().map(|f| f[0]).collect()
        }
    }

    #[test]
    fn a_source_waits_for_the_guest_and_is_heard_whole() {
        let inject = Arc::new(Inject::default());
        // One second that names its own frames, and a tail shorter than the reader's prime.
        let n = RATE as usize + 100;
        let file: Vec<f32> = (0..n).map(|i| i as f32 / n as f32).collect();
        let source = Source::File { path: "/x.wav".into(), gain: 1.0 };
        let once = Play { looped: false, ..Play::default() };
        let shared = Shared::default();
        let mut feeder = Feeder::new(inject.claim().expect("claim"), Player::new(&source, once, file.clone()));
        let now = Instant::now();
        for _ in 0..100 {
            feeder.step(&shared, now);
        }
        assert_eq!(feeder.claim.queued(), RATE as usize * 3 / 10, "the lead, however long nobody records");
        assert_eq!((shared.heard.load(Ordering::Relaxed), *shared.read_at.lock().expect("lock")), (0, None));
        let mut record = guest(&inject);
        let mut heard = Vec::new();
        while heard.len() < n + 4_800 {
            heard.extend(record(1_920));
            feeder.step(&shared, now);
        }
        for (i, want) in file.iter().enumerate() {
            assert!((heard[i] - want).abs() < 1e-3, "frame {i}: {} for {want}", heard[i]);
        }
        assert!(heard[n + 1..].iter().all(|s| *s == 0.0), "then silence");
        assert_eq!(shared.heard.load(Ordering::Relaxed), n as u64);
        assert!(shared.ended.load(Ordering::Relaxed) && shared.read_at.lock().expect("lock").is_some());
    }

    #[test]
    fn setting_replaces_the_source_and_off_gives_the_claim_back() {
        let inject = Arc::new(Inject::default());
        let mic = Mic::new(inject.clone());
        assert_eq!(mic.status(), Status::default());
        let tone = Source::Tone { hz: 1000.0, gain: 0.5 };
        mic.set(tone.clone(), Play::default()).expect("tone");
        let status = mic.status();
        assert_eq!((status.source, status.state, status.heard_ms), (tone.clone(), State::Waiting, 0));
        let missing = Source::File { path: std::env::temp_dir().join("simee-no-such.wav"), gain: 1.0 };
        assert!(mic.set(missing, Play::default()).expect_err("unreadable").contains("simee-no-such.wav"));
        assert_eq!(mic.status().source, tone, "the tone stays");
        mic.set(Source::Silence, Play::default()).expect("silence");
        assert!(inject.is_busy());
        mic.set(Source::Off, Play::default()).expect("off");
        assert!(!inject.is_busy() && mic.status() == Status::default());
        let _grpc = inject.claim().expect("claim");
        assert!(mic.set(tone, Play::default()).expect_err("busy").contains("injectAudio"));
    }
}
