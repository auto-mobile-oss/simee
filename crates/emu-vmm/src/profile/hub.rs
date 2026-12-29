//! Where the profiler's thread and the vCPU threads meet (#186), and the profiling session the
//! console starts and stops.
//!
//! On Hypervisor.framework a vCPU's registers can be read only on its own thread, so a sample is
//! taken there: each round the profiler's thread marks every vCPU in the guest as wanted and
//! forces them out together (`hv_vcpus_exit`, one call); each vCPU, back from `hv_vcpu_run`,
//! sees the mark, reads its registers, walks its stack while it is stopped (the stack can't
//! change under the walk) and answers before it goes back in. A vCPU waiting in the host (WFI,
//! or powered off) is away: the profiler's thread records it idle without stopping anything.
//! What the backend gives is a [`Bound`]: per-vCPU marks and answers, and a kick. KVM on x86 meets
//! the same way (`hv/kvm_x86.rs`), except that a halted vCPU waits in the kernel: it is kicked too,
//! and answers idle.
//!
//! Why kick rather than sample at the exits that happen anyway: under a CPU-bound guest the
//! exits are mostly the timer's, so samples taken at them would land where the timer interrupt
//! lands (its handler, or wherever the tick finds the guest), at the timer's rate rather than
//! the one asked for. A kick lands at the moment the round is due, wherever the guest is.
//!
//! The marks are rounds: an answer to a round the profiler's thread already gave up on (it waits
//! at most one period) is dropped, and a vCPU that goes away while marked answers idle itself,
//! so neither side waits on the other. Everything here is pure (the kick is the backend's
//! closure), so the protocol is tested on any host with threads standing in for vCPUs.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use sim_trace::profile::raw::{self, Stats};
use sim_trace::profile::{Mode, Sample, Stop};

use super::sampler::{Profiler, Schedule};

/// The longest session the console starts.
pub const MAX_SECONDS: u64 = 600;
/// The most samples a session keeps; past it they are counted as dropped. A `Sample` is 48 bytes
/// plus its `pcs` (8 bytes a frame, about 25 frames for a kernel stack, and the allocator's
/// header), roughly 270 bytes: 200 000 samples are about 54 MiB, under the 64 MiB budget for emu's
/// sample memory. (The 128-frame depth limit would make a worst case of about 220 MiB.)
pub const MAX_SAMPLES: usize = 200_000;
/// The longest a round waits for its answers, whatever the period.
const MAX_WAIT: Duration = Duration::from_millis(20);

/// Forces the vCPUs in a bitmask (bit n = vCPU n) out of the guest.
pub type Kick = Box<dyn Fn(u64) + Send + Sync>;

struct Slot {
    /// The round this vCPU is wanted for; 0: none.
    want: AtomicU64,
    /// Waiting in the host (WFI, powered off): idle, nothing to stop.
    away: AtomicBool,
    /// The answer: the round, the sample (`None`: its registers couldn't be read) and how long
    /// taking it kept the vCPU out of the guest.
    answer: Mutex<Option<(u64, Option<Sample>, u64)>>,
}

/// One boot's vCPUs, bound by the backend ([`Hub::bind`]).
pub struct Bound {
    slots: Box<[Slot]>,
    kick: Kick,
    answered: Mutex<u32>,
    /// The round being waited on: only its answers are tallied.
    current: AtomicU64,
    cv: Condvar,
    epoch: Instant,
}

impl Bound {
    /// Nanoseconds on the profile's clock (from the hub's creation).
    pub fn now_ns(&self) -> u64 {
        self.epoch.elapsed().as_nanos() as u64
    }

    pub fn vcpus(&self) -> u32 {
        self.slots.len() as u32
    }

    /// The round vCPU `idx` is wanted for, now claimed: the vCPU's side, called after each exit.
    /// One relaxed load when nothing is wanted.
    #[inline]
    pub fn wanted(&self, idx: usize) -> Option<u64> {
        let slot = self.slots.get(idx)?;
        if slot.want.load(Ordering::Relaxed) == 0 {
            return None;
        }
        match slot.want.swap(0, Ordering::SeqCst) {
            0 => None,
            round => Some(round),
        }
    }

    /// vCPU `idx`'s answer to `round`: its sample, or `None` when its registers couldn't be read.
    pub fn answer(&self, idx: usize, round: u64, sample: Option<Sample>, paused_ns: u64) {
        let Some(slot) = self.slots.get(idx) else { return };
        *slot.answer.lock().unwrap_or_else(PoisonError::into_inner) = Some((round, sample, paused_ns));
        // A late answer to an older round is kept in its slot (and judged by its round there),
        // but doesn't count toward this round's tally.
        if round == self.current.load(Ordering::SeqCst) {
            *self.answered.lock().unwrap_or_else(PoisonError::into_inner) += 1;
            self.cv.notify_all();
        }
    }

    /// vCPU `idx` starts (`true`) or stops waiting in the host. Going away while wanted answers
    /// idle, so the profiler's thread doesn't wait for a vCPU that won't exit.
    pub fn away(&self, idx: usize, away: bool) {
        let Some(slot) = self.slots.get(idx) else { return };
        slot.away.store(away, Ordering::SeqCst);
        if away && let Some(round) = self.wanted(idx) {
            self.answer(idx, round, Some(idle(self.now_ns(), idx as u32)), 0);
        }
    }

    /// Asks every vCPU for `round` and waits up to `wait` for the answers, recording them into
    /// `profiler`. Away vCPUs are recorded idle without being stopped.
    fn round(&self, round: u64, profiler: &mut Profiler, wait: Duration) {
        let ts = self.now_ns();
        {
            let mut answered = self.answered.lock().unwrap_or_else(PoisonError::into_inner);
            // Under the tally's lock: an answer counts for the round it names and no other.
            self.current.store(round, Ordering::SeqCst);
            *answered = 0;
        }
        let mut asked = 0u64;
        for (i, slot) in self.slots.iter().enumerate() {
            if slot.away.load(Ordering::SeqCst) {
                profiler.record(idle(ts, i as u32), 0);
                continue;
            }
            slot.want.store(round, Ordering::SeqCst);
            // It may have gone away between the check and the mark: then whoever clears the mark
            // first answers (`away` does the same from the vCPU's side).
            if slot.away.load(Ordering::SeqCst) && slot.want.compare_exchange(round, 0, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
                profiler.record(idle(ts, i as u32), 0);
                continue;
            }
            asked |= 1 << i;
        }
        if asked != 0 {
            (self.kick)(asked);
            let deadline = Instant::now() + wait;
            let n = asked.count_ones();
            let mut answered = self.answered.lock().unwrap_or_else(PoisonError::into_inner);
            while *answered < n {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                answered = self.cv.wait_timeout(answered, left).unwrap_or_else(PoisonError::into_inner).0;
            }
        }
        for (i, slot) in self.slots.iter().enumerate() {
            if asked & (1 << i) == 0 {
                continue;
            }
            // Withdraw an unclaimed mark first, so a late claim can't answer a round that's over.
            let _ = slot.want.compare_exchange(round, 0, Ordering::SeqCst, Ordering::SeqCst);
            match slot.answer.lock().unwrap_or_else(PoisonError::into_inner).take() {
                Some((r, Some(sample), paused)) if r == round => profiler.record(sample, paused),
                Some((r, None, paused)) if r == round => profiler.missed_read(i as u32, paused),
                // No answer in time (held at the clock's gate, a long device exit), or a stale one.
                _ => profiler.missed_read(i as u32, 0),
            }
        }
    }
}

fn idle(ts_ns: u64, vcpu: u32) -> Sample {
    Sample { ts_ns, vcpu, mode: Mode::Idle, pcs: Vec::new(), stop: Stop::NotWalked }
}

/// Unbinds the hub when dropped: held from the bind until the boot is over, so a boot that fails
/// after the bind leaves no sampler bound to vCPUs that never ran.
pub struct UnbindOnDrop<'a>(pub &'a Hub);

impl Drop for UnbindOnDrop<'_> {
    fn drop(&mut self) {
        self.0.unbind();
    }
}

/// What a session ended with.
#[derive(Clone, Debug, PartialEq)]
pub struct Finished {
    pub path: PathBuf,
    pub stats: Stats,
    pub samples: usize,
}

enum Session {
    None,
    Running { stop: Arc<AtomicBool>, thread: JoinHandle<Result<Finished, String>>, path: PathBuf },
    Done(Result<Finished, String>),
}

/// The profiler's side: the vCPUs of the running boot and the session. One per emu process,
/// kept across guest resets as the clock is.
pub struct Hub {
    bound: Mutex<Option<Arc<Bound>>>,
    session: Mutex<Session>,
    epoch: Instant,
    rounds: AtomicU64,
}

impl Default for Hub {
    fn default() -> Hub {
        Hub { bound: Mutex::new(None), session: Mutex::new(Session::None), epoch: Instant::now(), rounds: AtomicU64::new(0) }
    }
}

impl Hub {
    /// The backend's half, once per boot: `vcpus` vCPUs, all away until each says it runs, and
    /// how to force them out of the guest.
    pub fn bind(&self, vcpus: u32, kick: Kick) -> Arc<Bound> {
        let slots =
            (0..vcpus.min(64)).map(|_| Slot { want: AtomicU64::new(0), away: AtomicBool::new(true), answer: Mutex::new(None) }).collect();
        let bound =
            Arc::new(Bound { slots, kick, answered: Mutex::new(0), current: AtomicU64::new(0), cv: Condvar::new(), epoch: self.epoch });
        *self.bound.lock().unwrap_or_else(PoisonError::into_inner) = Some(bound.clone());
        bound
    }

    /// The boot is over: rounds until the next bind sample nothing.
    pub fn unbind(&self) {
        *self.bound.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    pub fn is_bound(&self) -> bool {
        self.bound.lock().unwrap_or_else(PoisonError::into_inner).is_some()
    }

    /// Starts a session: `rate_hz` rounds a second for `seconds`, written to `path` when it ends.
    pub fn start(self: &Arc<Self>, rate_hz: u32, seconds: u64, path: PathBuf) -> Result<(), String> {
        if !(1..=MAX_SECONDS).contains(&seconds) {
            return Err(format!("seconds must be from 1 to {MAX_SECONDS}"));
        }
        let Some(vcpus) = self.bound.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map(|b| b.vcpus()) else {
            return Err(
                "no vCPU sampler here: the backend doesn't profile (Hypervisor.framework and simee's x86 board on KVM do; simee's own x86-64 CPU doesn't), or the guest isn't running"
                    .into(),
            );
        };
        let mut session = self.session.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(*session, Session::Running { .. }) {
            return Err("a profile is already running: profile stop ends it".into());
        }
        let schedule = Schedule::new(rate_hz, seconds * 1_000_000_000, self.now_ns())?;
        let max = MAX_SAMPLES.min((u64::from(rate_hz) * seconds * u64::from(vcpus)) as usize + u64::from(vcpus) as usize);
        let profiler = Profiler::new(schedule, vcpus, max);
        let stop = Arc::new(AtomicBool::new(false));
        let (hub, flag, out) = (self.clone(), stop.clone(), path.clone());
        let thread = std::thread::Builder::new()
            .name("vm-profiler".into())
            .spawn(move || {
                // Rounds are due every millisecond at 1 kHz: keep the thread on time.
                emu_hvf::host::set_qos(emu_hvf::host::Qos::UserInitiated);
                let profiler = hub.run(profiler, &flag);
                hub.finish(profiler, rate_hz, &out)
            })
            .map_err(|e| format!("starting the profiler thread: {e}"))?;
        *session = Session::Running { stop, thread, path };
        Ok(())
    }

    /// Ends a running session early and writes it. Without one, what the last one ended with.
    pub fn stop(&self) -> Result<Finished, String> {
        let mut session = self.session.lock().unwrap_or_else(PoisonError::into_inner);
        match std::mem::replace(&mut *session, Session::None) {
            Session::None => Err("no profile has run: profile start <rate> <seconds> starts one".into()),
            Session::Running { stop, thread, .. } => {
                stop.store(true, Ordering::SeqCst);
                let r = thread.join().unwrap_or_else(|_| Err("the profiler thread panicked".into()));
                *session = Session::Done(r.clone());
                r
            }
            Session::Done(r) => {
                *session = Session::Done(r.clone());
                r
            }
        }
    }

    /// `running <path>`, `done <path> ...`, `failed <why>` or `none`.
    pub fn status(&self) -> String {
        let mut session = self.session.lock().unwrap_or_else(PoisonError::into_inner);
        if let Session::Running { thread, .. } = &*session
            && thread.is_finished()
            && let Session::Running { thread, .. } = std::mem::replace(&mut *session, Session::None)
        {
            *session = Session::Done(thread.join().unwrap_or_else(|_| Err("the profiler thread panicked".into())));
        }
        match &*session {
            Session::None => "none".into(),
            Session::Running { path, .. } => format!("running {}", path.display()),
            Session::Done(Ok(f)) => format!("done {}", line(f)),
            Session::Done(Err(e)) => format!("failed {e}"),
        }
    }

    fn now_ns(&self) -> u64 {
        self.epoch.elapsed().as_nanos() as u64
    }

    /// The rounds, until the schedule ends or `stop`.
    fn run(&self, mut profiler: Profiler, stop: &AtomicBool) -> Profiler {
        while let Some(due) = profiler.schedule.due() {
            if stop.load(Ordering::SeqCst) {
                break;
            }
            let now = self.now_ns();
            if due > now {
                std::thread::sleep(Duration::from_nanos(due - now));
                continue;
            }
            let bound = self.bound.lock().unwrap_or_else(PoisonError::into_inner).clone();
            let period = Duration::from_secs_f64(1.0 / profiler.schedule.rate_hz());
            if let Some(b) = bound {
                let round = self.rounds.fetch_add(1, Ordering::Relaxed) + 1;
                b.round(round, &mut profiler, period.min(MAX_WAIT));
            }
            profiler.end_round(self.now_ns());
        }
        profiler
    }

    fn finish(&self, profiler: Profiler, requested_hz: u32, path: &Path) -> Result<Finished, String> {
        let elapsed = self.now_ns().saturating_sub(profiler.schedule.start_ns());
        let stats = Stats {
            requested_hz,
            rate_hz: profiler.schedule.rate_hz(),
            vcpus: profiler.overhead.paused_ns().len() as u32,
            duration_ns: elapsed,
            rounds: profiler.schedule.rounds(),
            missed: profiler.schedule.missed(),
            slowed: profiler.slowed,
            unreadable: profiler.unreadable,
            dropped: profiler.dropped,
            overhead: profiler.overhead.fraction(elapsed),
            per_sample_ns: profiler.overhead.per_sample_ns(),
        };
        let tmp = path.with_extension("tmp");
        // Streamed: the text of a full session is as large as the samples themselves.
        std::fs::File::create(&tmp)
            .and_then(|file| {
                let mut out = std::io::BufWriter::new(file);
                raw::write_to(&mut out, &stats, &profiler.samples)?;
                out.into_inner().map_err(std::io::IntoInnerError::into_error)?.sync_all()
            })
            .and_then(|()| std::fs::rename(&tmp, path))
            .map_err(|e| format!("writing the profile to {}: {e}", path.display()))?;
        Ok(Finished { path: path.to_path_buf(), stats, samples: profiler.samples.len() })
    }
}

/// A finished session in one line: the path, then `key=value` numbers.
pub fn line(f: &Finished) -> String {
    let s = &f.stats;
    format!(
        "{} samples={} rounds={} missed={} unreadable={} dropped={} rate_hz={} slowed={} overhead={:.5} per_sample_ns={}",
        f.path.display(),
        f.samples,
        s.rounds,
        s.missed,
        s.unreadable,
        s.dropped,
        s.rate_hz,
        s.slowed,
        s.overhead,
        s.per_sample_ns
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// vCPU threads that loop "in the guest" until kicked, answer, and go back; `away` ones never
    /// run. Returns the bound and a stop flag for the threads.
    fn fake_vcpus(hub: &Hub, n: u32, away: &[usize], answer_depth: usize) -> (Arc<Bound>, Arc<AtomicBool>, Vec<JoinHandle<()>>) {
        let kicked: Arc<Vec<AtomicBool>> = Arc::new((0..n).map(|_| AtomicBool::new(false)).collect());
        let k = kicked.clone();
        let bound = hub.bind(
            n,
            Box::new(move |mask| {
                for (i, f) in k.iter().enumerate() {
                    if mask & (1 << i) != 0 {
                        f.store(true, Ordering::SeqCst);
                    }
                }
            }),
        );
        let done = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::new();
        for idx in 0..n as usize {
            if away.contains(&idx) {
                continue;
            }
            bound.away(idx, false);
            let (b, kicked, done) = (bound.clone(), kicked.clone(), done.clone());
            threads.push(std::thread::spawn(move || {
                while !done.load(Ordering::SeqCst) {
                    if !kicked[idx].swap(false, Ordering::SeqCst) {
                        std::thread::yield_now();
                        continue;
                    }
                    if let Some(round) = b.wanted(idx) {
                        let pcs = (0..answer_depth as u64).map(|d| 0xffff_ffc0_0800_0000 + d * 4).collect();
                        let s = Sample { ts_ns: b.now_ns(), vcpu: idx as u32, mode: Mode::Kernel, pcs, stop: Stop::End };
                        b.answer(idx, round, Some(s), 1_000);
                    }
                }
            }));
        }
        (bound, done, threads)
    }

    fn profiler(vcpus: u32, rounds: u64) -> Profiler {
        Profiler::new(Schedule::new(1000, rounds * 1_000_000, 0).expect("schedule"), vcpus, 10_000)
    }

    #[test]
    fn running_vcpus_answer_their_kick_and_away_ones_are_idle() {
        let hub = Hub::default();
        let (bound, done, threads) = fake_vcpus(&hub, 3, &[2], 2);
        let mut p = profiler(3, 10);
        for round in 1..=5 {
            bound.round(round, &mut p, Duration::from_secs(5));
        }
        done.store(true, Ordering::SeqCst);
        threads.into_iter().for_each(|t| t.join().expect("vcpu"));
        let by_mode = |m| p.samples.iter().filter(|s| s.mode == m).count();
        assert_eq!((by_mode(Mode::Kernel), by_mode(Mode::Idle), p.unreadable), (10, 5, 0));
        assert!(p.samples.iter().filter(|s| s.mode == Mode::Idle).all(|s| s.vcpu == 2));
        // Idle samples cost their vCPU nothing; each answer said 1 µs.
        assert_eq!(p.overhead.paused_ns(), [5_000, 5_000, 0]);
    }

    #[test]
    fn a_vcpu_that_never_answers_is_unreadable_and_its_late_answer_is_dropped() {
        let hub = Hub::default();
        let bound = hub.bind(1, Box::new(|_| {}));
        bound.away(0, false);
        let mut p = profiler(1, 10);
        let t = Instant::now();
        bound.round(1, &mut p, Duration::from_millis(5));
        assert!(t.elapsed() >= Duration::from_millis(5));
        assert_eq!((p.samples.len(), p.unreadable), (0, 1));
        // The mark was withdrawn: the vCPU, back at last, finds nothing to answer.
        assert_eq!(bound.wanted(0), None);
        // An answer to a round that's over doesn't count for the next.
        bound.answer(0, 1, Some(idle(0, 0)), 9);
        let mut q = profiler(1, 10);
        bound.round(2, &mut q, Duration::from_millis(1));
        assert_eq!((q.samples.len(), q.unreadable), (0, 1));
    }

    #[test]
    fn going_away_while_wanted_answers_idle() {
        let hub = Hub::default();
        let bound = hub.bind(1, Box::new(|_| {}));
        bound.away(0, false);
        let b = bound.clone();
        // The "vCPU" parks in WFI just after the round marks it.
        let parker = std::thread::spawn(move || {
            while b.slots[0].want.load(Ordering::SeqCst) == 0 {
                std::thread::yield_now();
            }
            b.away(0, true);
        });
        let mut p = profiler(1, 10);
        bound.round(7, &mut p, Duration::from_secs(5));
        parker.join().expect("parker");
        assert_eq!((p.samples.len(), p.samples[0].mode, p.unreadable), (1, Mode::Idle, 0));
    }

    #[test]
    fn a_session_runs_its_rounds_and_writes_a_profile_that_reads_back() {
        let dir = std::env::temp_dir().join(format!("hub-session-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("p.samples");
        let hub = Arc::new(Hub::default());
        assert!(hub.start(1000, 1, path.clone()).expect_err("unbound").contains("no vCPU sampler"));
        assert_eq!(hub.status(), "none");
        assert!(hub.stop().is_err());
        let (_bound, done, threads) = fake_vcpus(&hub, 2, &[], 3);
        hub.start(100, 1, path.clone()).expect("start");
        assert!(hub.start(100, 1, path.clone()).expect_err("twice").contains("already running"));
        assert!(hub.status().starts_with("running "), "{}", hub.status());
        std::thread::sleep(Duration::from_millis(200));
        let f = hub.stop().expect("stop");
        done.store(true, Ordering::SeqCst);
        threads.into_iter().for_each(|t| t.join().expect("vcpu"));
        assert!(f.stats.rounds >= 5 && f.stats.rounds < 100, "{f:?}");
        // Every read of each vCPU in each round is a sample, or unreadable when a loaded host
        // let it miss its answer time.
        assert_eq!(f.samples as u64 + f.stats.unreadable + f.stats.dropped, f.stats.rounds * 2, "{f:?}");
        let (stats, samples) = raw::parse(&std::fs::read_to_string(&path).expect("read")).expect("parse");
        assert_eq!((stats, samples.len()), (f.stats.clone(), f.samples));
        assert!(samples.iter().all(|s| s.pcs.len() == 3 && s.mode == Mode::Kernel));
        assert!(hub.status().starts_with(&format!("done {} samples=", path.display())), "{}", hub.status());
        assert_eq!(hub.stop().expect("again"), f, "stop after the end says how it ended");
        assert!(hub.start(10, 0, path.clone()).expect_err("zero seconds").contains("seconds"));
        assert!(hub.start(1, 1, path).expect_err("rate").contains("rate"));
        hub.unbind();
        assert!(!hub.is_bound());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_late_answer_to_an_older_round_isnt_counted_for_the_current_one() {
        let hub = Hub::default();
        let bound = hub.bind(2, Box::new(|_| {}));
        bound.away(0, false);
        bound.away(1, false);
        // Round 1 gave up on both vCPUs; vCPU 0's answer to it arrives while round 2 waits.
        let mut p = profiler(2, 10);
        bound.round(1, &mut p, Duration::from_millis(1));
        let b = bound.clone();
        let late = std::thread::spawn(move || {
            while b.current.load(Ordering::SeqCst) != 2 {
                std::thread::yield_now();
            }
            b.answer(0, 1, Some(idle(0, 0)), 0);
        });
        let mut q = profiler(2, 10);
        let t = Instant::now();
        bound.round(2, &mut q, Duration::from_millis(200));
        late.join().expect("late");
        // Nobody answered round 2: the round waited its whole time rather than ending on the
        // stale answer, and both vCPUs are unreadable.
        assert!(t.elapsed() >= Duration::from_millis(200), "{:?}", t.elapsed());
        assert_eq!((q.samples.len(), q.unreadable), (0, 2));
        assert_eq!(*bound.answered.lock().expect("tally"), 0);
    }

    #[test]
    fn a_session_keeps_at_most_max_samples_and_counts_the_rest_as_dropped() {
        let hub = Hub::default();
        let (bound, done, threads) = fake_vcpus(&hub, 1, &[], 1);
        let mut p = Profiler::new(Schedule::new(1000, 10_000_000, 0).expect("schedule"), 1, 3);
        for round in 1..=5 {
            bound.round(round, &mut p, Duration::from_secs(5));
        }
        done.store(true, Ordering::SeqCst);
        threads.into_iter().for_each(|t| t.join().expect("vcpu"));
        assert_eq!((p.samples.len(), p.dropped), (3, 2));
        // The session's cap keeps the samples within the memory budget: about 270 bytes each.
        const { assert!(MAX_SAMPLES * 270 < 64 << 20) };
    }

    #[test]
    fn dropping_the_guard_unbinds_the_hub() {
        let hub = Hub::default();
        hub.bind(2, Box::new(|_| {}));
        {
            let _guard = UnbindOnDrop(&hub);
            assert!(hub.is_bound());
        }
        assert!(!hub.is_bound());
        assert!(Arc::new(hub).start(100, 1, PathBuf::from("/x")).expect_err("unbound").contains("no vCPU sampler"));
    }
}
