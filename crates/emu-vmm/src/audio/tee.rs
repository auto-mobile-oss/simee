//! The audio tee (#1058): while any holder asks for it, what the guest plays goes to a ring file
//! (`sim_core::audio_tee`) as stereo s16 with the host time each buffer starts playing, for a
//! recorder in another process to place on its clock.
//!
//! It is a [`Tap`] listener with a thread of its own, so it never slows the card or the guest's
//! audio timing: a listener that falls behind loses buffers (counted, and the next record says
//! it doesn't continue the last), and a full disk ends the tee with its error in the status.
//! Holders are named (a recorder's own id), so two recorders of one device share one ring and
//! one stopping never ends the other's audio; the ring and its thread go when the last lets go.
//! A holder named `rec-<pid>-<n>` whose process is gone is dropped at the next hold or status, so
//! a recorder that died without letting go doesn't keep the tee (and its copy per buffer) alive.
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
    /// Why the writer a hold replaced had stopped: readers of its (removed) ring never see it.
    last_error: Option<String>,
}

/// The tee of one card's tap into one ring file.
pub struct Tee {
    tap: Arc<Tap>,
    path: PathBuf,
    layout: Layout,
    inner: Mutex<Inner>,
    /// Whether a process no longer exists (replaced in tests).
    gone: fn(u32) -> bool,
}

/// Whether `holder` is a name a console line can carry and a status can list: printable, no
/// spaces, and none of `,` (a status lists holders joined by it) or `:` (its fields' separator).
pub fn valid_holder(holder: &str) -> bool {
    !holder.is_empty() && holder.len() <= MAX_HOLDER_LEN && holder.bytes().all(|b| b.is_ascii_graphic() && b != b',' && b != b':')
}

/// The process a holder named `rec-<pid>-<n>` stands for; `None` for any other name (`rec-5` is a
/// name chosen by hand, never judged).
pub fn holder_pid(holder: &str) -> Option<u32> {
    let (pid, n) = holder.strip_prefix("rec-")?.split_once('-')?;
    n.parse::<u64>().ok()?;
    pid.parse().ok()
}

/// Whether no process `pid` exists (another user's live process answers EPERM, so isn't gone).
#[cfg(unix)]
fn process_gone(pid: u32) -> bool {
    i32::try_from(pid).is_ok_and(|p| {
        rustix::process::Pid::from_raw(p).is_none_or(|p| rustix::process::test_kill_process(p).is_err_and(|e| e == rustix::io::Errno::SRCH))
    })
}

#[cfg(windows)]
fn process_gone(pid: u32) -> bool {
    !emu_hvf::host::process_alive(pid)
}

impl Tee {
    /// A tee of `tap` into the ring at `path` (made on the first hold, removed on the last).
    pub fn new(tap: Arc<Tap>, path: PathBuf) -> Tee {
        Tee::with_layout(tap, path, Layout { slots: DEFAULT_SLOTS, slot_len: DEFAULT_SLOT_LEN })
    }

    pub fn with_layout(tap: Arc<Tap>, path: PathBuf, layout: Layout) -> Tee {
        Tee { tap, path, layout, inner: Mutex::new(Inner::default()), gone: process_gone }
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
        self.drop_dead_holders(&mut inner);
        // A writer that ended (a full disk) is replaced: the hold is for a ring that advances.
        if inner.running.as_ref().is_some_and(|r| r.thread.is_finished()) {
            let why = self.report(&inner).error;
            self.stop(&mut inner);
            inner.last_error = why;
        }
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
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        self.drop_dead_holders(&mut inner);
        self.report(&inner)
    }

    /// Drops holders whose process is gone; the ring stops when none remain.
    fn drop_dead_holders(&self, inner: &mut Inner) {
        let before = inner.holders.len();
        inner.holders.retain(|h| !holder_pid(h).is_some_and(self.gone));
        if before != inner.holders.len() && inner.holders.is_empty() {
            self.stop(inner);
        }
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
        s.error = s.error.or_else(|| inner.last_error.clone());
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
        inner.last_error = None;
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
    fn holder_names_refuse_the_status_separators() {
        for ok in ["rec-1", "rec-4242-3", "a.b_c"] {
            assert!(valid_holder(ok), "{ok}");
        }
        for bad in ["", "a b", "a,b", "a:b", "rec-1,rec-2", "tab\t", "é"] {
            assert!(!valid_holder(bad), "{bad:?}");
        }
        assert_eq!(
            (holder_pid("rec-4242-3"), holder_pid("rec-x-1"), holder_pid("other-1-2"), holder_pid("rec-7"), holder_pid("rec-7-x")),
            (Some(4242), None, None, None, None)
        );
    }

    /// A writer that hit an error is not left as the tee: the next hold starts a new one.
    #[test]
    fn a_hold_after_the_writer_ended_records_again() {
        let tap = Arc::new(Tap::default());
        tap.set_card(true);
        let path = temp("restart");
        let tee = Tee::new(tap.clone(), path.clone());
        tee.hold("rec-1").expect("hold");
        // End the writer the way a write error does: its thread returns.
        {
            let inner = tee.inner.lock().expect("inner");
            inner.running.as_ref().expect("running").stop.store(true, Ordering::Release);
        }
        wait_for(|| !tee.status().running);
        assert!(!tee.status().running, "the finished writer reports stopped");
        tee.hold("rec-2").expect("hold again");
        let status = tee.status();
        assert_eq!(status.error, None, "this writer ended by request, not on an error");
        assert!(status.running && status.holders == ["rec-1", "rec-2"], "{status:?}");
        let mut reader = Reader::open(std::fs::File::open(&path).expect("ring")).expect("reader");
        tap.offer_at(MONO16, &[1, 0], 5_000);
        wait_for(|| tee.status().records == 1);
        assert_eq!(reader.read_next().expect("read").expect("record").t_mono_ns, 5_000);
        drop(tee);
        let _ = std::fs::remove_dir_all(path.parent().expect("dir"));
    }

    /// A recorder that died without letting go doesn't keep the tee: its holder goes at the next
    /// hold, and the ring when none is left.
    #[test]
    fn holders_whose_process_is_gone_are_dropped() {
        let tap = Arc::new(Tap::default());
        tap.set_card(true);
        let path = temp("dead");
        let mut tee = Tee::new(tap.clone(), path.clone());
        tee.gone = |pid| pid == 999_999_999;
        tee.hold("rec-999999999-1").expect("hold");
        tee.hold("named-by-hand").expect("not a rec-<pid> name: never judged");
        tee.hold("rec-999999999").expect("no -<n>: named by hand, never judged");
        tee.hold("rec-1-1").expect("hold");
        assert_eq!(tee.status().holders, ["named-by-hand", "rec-1-1", "rec-999999999"], "the dead one went with the status");
        assert!(tee.status().running);
        tee.release("named-by-hand").expect("release");
        tee.release("rec-999999999").expect("release");
        tee.release("rec-1-1").expect("release");
        tee.hold("rec-999999999-2").expect("hold");
        assert!(path.exists());
        // Only dead holders: the next hold stops the ring they kept, then starts its own.
        tee.hold("rec-1-2").expect("hold");
        assert_eq!(tee.status().holders, ["rec-1-2"]);
        tee.release("rec-1-2").expect("release");
        tee.hold("rec-999999999-3").expect("hold");
        assert!(tee.status().holders.is_empty(), "dead on the next look");
        assert!(!path.exists() && !tap.is_active(), "no holder left: the ring and its listener are gone");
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
