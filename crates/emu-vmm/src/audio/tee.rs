//! The audio tee (#1058): while any holder asks for it, what the guest plays goes to a ring file
//! (`sim_core::audio_tee`) as stereo s16 with the host time each buffer starts playing, for a
//! recorder in another process to place on its clock.
//!
//! It is a [`Tap`] listener with a thread of its own, so it never slows the card or the guest's
//! audio timing: a listener that falls behind loses buffers (counted, and the next record says
//! it doesn't continue the last), and a full disk ends the tee with its error in the status.
//! Holders are named (a recorder's own id), so two recorders of one device share one ring and
//! one stopping never ends the other's audio; the ring and its thread go when the last lets go.
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use sim_core::audio_tee::{DEFAULT_SLOT_LEN, DEFAULT_SLOTS, Layout, Writer};

use super::tap::{Played, Subscription, Tap};

/// Buffers the tee's listener may fall behind by (each about one guest period, 10 ms).
const DEPTH: usize = 64;
/// The most holders at once: each is a name kept until it lets go.
pub const MAX_HOLDERS: usize = 16;
/// The longest holder name.
pub const MAX_HOLDER_LEN: usize = 64;

/// What `audio tee status` reports.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TeeStatus {
    pub running: bool,
    pub path: PathBuf,
    pub holders: Vec<String>,
    /// Records written to the ring since it started.
    pub records: u64,
    pub frames: u64,
    /// Frames the listener lost because its queue was full.
    pub dropped_frames: u64,
    /// Why the ring stopped being written (a full disk).
    pub error: Option<String>,
}

#[derive(Default)]
struct Stats {
    records: AtomicU64,
    frames: AtomicU64,
    dropped: AtomicU64,
    error: Mutex<Option<String>>,
}

struct Running {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
    stats: Arc<Stats>,
}

#[derive(Default)]
struct Inner {
    holders: BTreeSet<String>,
    running: Option<Running>,
}

/// The tee of one card's tap into one ring file.
pub struct Tee {
    tap: Arc<Tap>,
    path: PathBuf,
    layout: Layout,
    inner: Mutex<Inner>,
}

/// Whether `holder` is a name a console line can carry and a status can list.
pub fn valid_holder(holder: &str) -> bool {
    !holder.is_empty() && holder.len() <= MAX_HOLDER_LEN && holder.bytes().all(|b| b.is_ascii_graphic())
}

impl Tee {
    /// A tee of `tap` into the ring at `path` (made on the first hold, removed on the last).
    pub fn new(tap: Arc<Tap>, path: PathBuf) -> Tee {
        Tee::with_layout(tap, path, Layout { slots: DEFAULT_SLOTS, slot_len: DEFAULT_SLOT_LEN })
    }

    pub fn with_layout(tap: Arc<Tap>, path: PathBuf, layout: Layout) -> Tee {
        Tee { tap, path, layout, inner: Mutex::new(Inner::default()) }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Adds `holder` (again is fine) and starts the ring when it is the first; the ring's path.
    pub fn hold(&self, holder: &str) -> Result<PathBuf, String> {
        if !valid_holder(holder) {
            return Err(format!("a holder is 1 to {MAX_HOLDER_LEN} printable characters without spaces"));
        }
        if !self.tap.has_card() {
            return Err("this device has no sound card to tee".into());
        }
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if !inner.holders.contains(holder) && inner.holders.len() >= MAX_HOLDERS {
            return Err(format!("the tee has {MAX_HOLDERS} holders already; one must stop first"));
        }
        if inner.running.is_none() {
            inner.running = Some(self.start()?);
        }
        inner.holders.insert(holder.to_owned());
        Ok(self.path.clone())
    }

    /// Removes `holder`; the last one stops the ring and removes its file. The status as it ended.
    pub fn release(&self, holder: &str) -> Result<TeeStatus, String> {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if !inner.holders.remove(holder) {
            return Err(format!("{holder} doesn't hold the tee"));
        }
        let status = self.report(&inner);
        if inner.holders.is_empty() {
            self.stop(&mut inner);
            return Ok(TeeStatus { running: false, ..status });
        }
        Ok(status)
    }

    pub fn status(&self) -> TeeStatus {
        self.report(&self.inner.lock().unwrap_or_else(|p| p.into_inner()))
    }

    fn report(&self, inner: &Inner) -> TeeStatus {
        let mut s = TeeStatus { path: self.path.clone(), holders: inner.holders.iter().cloned().collect(), ..TeeStatus::default() };
        if let Some(r) = &inner.running {
            s.running = !r.thread.is_finished();
            s.records = r.stats.records.load(Ordering::Relaxed);
            s.frames = r.stats.frames.load(Ordering::Relaxed);
            s.dropped_frames = r.stats.dropped.load(Ordering::Relaxed);
            s.error = r.stats.error.lock().unwrap_or_else(|p| p.into_inner()).clone();
        }
        s
    }

    fn start(&self) -> Result<Running, String> {
        use sim_core::hostfs::OpenOptionsExt as _;
        // The tee's own file, the user's alone; one left by a crash of this pid is rewritten.
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&self.path)
            .map_err(|e| format!("cannot open {}: {e}", self.path.display()))?;
        let writer = Writer::create(file, self.layout).map_err(|e| format!("{}: {e}", self.path.display()))?;
        // Subscribed before the hold returns: nothing the guest plays after it is missed.
        let listener = self.tap.subscribe(DEPTH);
        let (stop, stats) = (Arc::new(AtomicBool::new(false)), Arc::new(Stats::default()));
        let thread = {
            let (stop, stats) = (stop.clone(), stats.clone());
            std::thread::Builder::new().name("snd-tee".into()).spawn(move || run(listener, writer, &stop, &stats))
        };
        match thread {
            Ok(thread) => Ok(Running { stop, thread, stats }),
            Err(e) => {
                let _ = std::fs::remove_file(&self.path);
                Err(format!("tee thread: {e}"))
            }
        }
    }

    fn stop(&self, inner: &mut Inner) {
        if let Some(r) = inner.running.take() {
            r.stop.store(true, Ordering::Release);
            let _ = r.thread.join();
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

impl Drop for Tee {
    fn drop(&mut self) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.holders.clear();
        self.stop(&mut inner);
    }
}

/// How often the thread looks at its stop flag while the guest is silent.
const IDLE: Duration = Duration::from_millis(50);

/// Stereo s16 from the guest's samples (mono to both sides); S16 comes back exactly.
pub fn stereo_s16(played: &Played, out: &mut Vec<i16>) {
    let mut frames = Vec::with_capacity(played.data.len() / played.format.frame_bytes().max(1));
    super::decode(played.format.format, usize::from(played.format.channels), &played.data, &mut frames);
    out.clear();
    out.extend(frames.iter().flat_map(|f| f.map(|v| (v * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16)));
}

fn run<F: sim_core::audio_tee::At>(listener: Subscription, mut writer: Writer<F>, stop: &AtomicBool, stats: &Stats) {
    let (mut pcm, mut dropped) = (Vec::new(), 0);
    while !stop.load(Ordering::Acquire) {
        let played = match listener.recv_played(IDLE) {
            Ok(p) => p,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        if listener.dropped() != dropped {
            dropped = listener.dropped();
            stats.dropped.store(dropped, Ordering::Relaxed);
            writer.gap();
        }
        stereo_s16(&played, &mut pcm);
        let before = writer.head();
        if let Err(e) = writer.push(played.t_mono_ns, played.format.rate, &pcm) {
            *stats.error.lock().unwrap_or_else(|p| p.into_inner()) = Some(e.to_string());
            return;
        }
        stats.records.fetch_add(writer.head() - before, Ordering::Relaxed);
        stats.frames.fetch_add((pcm.len() / 2) as u64, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use sim_core::audio_tee::{Reader, SLOT_HEADER_LEN};

    use super::super::Format;
    use super::super::tap::PcmFormat;
    use super::*;

    const MONO16: PcmFormat = PcmFormat { rate: 16_000, channels: 1, format: Format::S16 };

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("emu-tee-{}-{name}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        dir.join("audio-tee.ring")
    }

    fn wait_for(mut done: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(std::time::Instant::now() < deadline, "timed out");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn stereo_s16_spreads_mono_and_scales_floats() {
        let mut out = Vec::new();
        stereo_s16(&Played { format: MONO16, data: vec![0x00, 0x40, 0x01, 0x80], t_mono_ns: 0 }, &mut out);
        assert_eq!(out, [16_384, 16_384, -32_767, -32_767], "exactly as the guest wrote it");
        let f32s = PcmFormat { rate: 48_000, channels: 2, format: Format::F32 };
        let data = [0.5f32, -2.0].iter().flat_map(|v| v.to_le_bytes()).collect();
        stereo_s16(&Played { format: f32s, data, t_mono_ns: 0 }, &mut out);
        assert_eq!(out, [16_384, -32_768], "clamped");
    }

    #[test]
    fn holders_share_one_ring_and_the_last_one_out_removes_it() {
        let tap = Arc::new(Tap::default());
        let path = temp("holders");
        let tee = Tee::new(tap.clone(), path.clone());
        assert_eq!(tee.hold("rec-1").expect_err("refused"), "this device has no sound card to tee");
        tap.set_card(true);
        assert!(tee.hold("two words").is_err() && tee.hold("").is_err());
        assert_eq!(tee.hold("rec-1"), Ok(path.clone()));
        let mut reader = Reader::open(std::fs::File::open(&path).expect("ring")).expect("reader");
        assert_eq!(tee.hold("rec-2"), Ok(path.clone()));
        assert_eq!(tee.hold("rec-1"), Ok(path.clone()), "again is fine");
        tap.offer_at(MONO16, &[1, 0, 2, 0], 7_000);
        wait_for(|| tee.status().records == 1);
        let rec = reader.read_next().expect("read").expect("record");
        assert_eq!((rec.t_mono_ns, rec.rate, rec.pcm), (7_000, 16_000, vec![1, 1, 2, 2]));
        assert!(rec.discontinuity, "the ring's first record");
        assert_eq!(tee.release("rec-3").expect_err("refused"), "rec-3 doesn't hold the tee");
        let one = tee.release("rec-1").expect("release");
        assert!(one.running && one.holders == ["rec-2"], "{one:?}");
        assert!(path.exists());
        let last = tee.release("rec-2").expect("release");
        assert_eq!((last.running, last.records, last.frames), (false, 1, 2));
        assert!(!path.exists(), "the last holder's release removes the ring");
        assert!(!tap.is_active(), "and its listener");
        let _ = std::fs::remove_dir_all(path.parent().expect("dir"));
    }

    #[test]
    fn holders_are_bounded_and_drop_removes_the_ring() {
        let tap = Arc::new(Tap::default());
        tap.set_card(true);
        let path = temp("bounded");
        let tee = Tee::with_layout(tap.clone(), path.clone(), Layout { slots: 2, slot_len: SLOT_HEADER_LEN as u32 + 16 });
        for i in 0..MAX_HOLDERS {
            tee.hold(&format!("h{i}")).expect("hold");
        }
        assert!(tee.hold("one-more").expect_err("refused").contains("16 holders"));
        assert!(tee.status().running);
        drop(tee);
        assert!(!path.exists());
        assert!(!tap.is_active());
        let _ = std::fs::remove_dir_all(path.parent().expect("dir"));
    }

    #[test]
    fn a_ring_that_cannot_be_made_refuses_the_hold() {
        let tap = Arc::new(Tap::default());
        tap.set_card(true);
        let tee = Tee::new(tap.clone(), PathBuf::from("/nonexistent-dir/audio-tee.ring"));
        assert!(tee.hold("rec").expect_err("refused").starts_with("cannot open /nonexistent-dir/audio-tee.ring: "));
        assert!(tee.status().holders.is_empty() && !tap.is_active());
    }
}
