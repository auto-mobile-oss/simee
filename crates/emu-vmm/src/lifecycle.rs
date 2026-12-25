//! A machine's life in the process, whichever board it is: why it ended ([`Outcome`]), asking it to
//! stop ([`request_stop`]), its exit counters while it tears down and what the teardown is at.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::vcpu::Cpus;
pub use crate::vcpu::StopReason;

pub struct Outcome {
    pub reason: StopReason,
    pub uptime: Duration,
    /// Per-vCPU exit counters: (name, count).
    pub exits: Vec<Vec<(&'static str, u64)>>,
    /// virtio QueueNotify stores the hypervisor completed in the kernel (ioeventfd), which never
    /// show up as exits: 0 on Hypervisor.framework, which has no such path.
    pub kernel_notifies: u64,
}

/// The running machine's vCPUs, so [`request_stop`] reaches its stop loop directly instead of
/// the loop polling the flag. One machine per process (Hypervisor.framework allows one VM).
static RUNNING: Mutex<Option<Weak<Cpus>>> = Mutex::new(None);

/// Asks the machine `run` is running (or the next one it starts) to stop: sets `stop`, the flag
/// passed to `run`, and wakes the running machine's stop loop. Callable from any thread,
/// including a signal-watching one.
pub fn request_stop(stop: &AtomicBool) {
    stop.store(true, Ordering::SeqCst);
    // The lock is held throughout: the upgraded reference must not outlive the machine's own, or
    // this thread could end up dropping its devices after the VM and RAM. (`Cpus::request_stop`
    // never takes `RUNNING`.)
    let running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(cpus) = running.as_ref().and_then(Weak::upgrade) {
        cpus.request_stop(StopReason::Requested);
    }
}

/// The exit counters of the machine running (or the last one that ran), readable while it tears
/// down: a stop that overruns still reports them ([`exit_counts`]).
static EXIT_STATS: Mutex<Option<Arc<[crate::vcpu::ExitStats]>>> = Mutex::new(None);

/// Makes `cpus` the machine [`exit_counts`] reads.
pub(crate) fn publish_exits(cpus: &Cpus) {
    *EXIT_STATS.lock().unwrap_or_else(PoisonError::into_inner) = Some(cpus.stats.clone());
}

/// Per-vCPU exit counters (name, count) of the running or last machine; `None` before any ran.
pub fn exit_counts() -> Option<Vec<Vec<(&'static str, u64)>>> {
    let stats = EXIT_STATS.lock().unwrap_or_else(PoisonError::into_inner).clone()?;
    Some(stats.iter().map(|s| s.snapshot().to_vec()).collect())
}

/// What the teardown is doing and since when ([`teardown_step`]).
static TEARDOWN: Mutex<Option<(String, Instant)>> = Mutex::new(None);

/// The last step `boot_and_run` marks: what runs after the machine is released and before
/// the caller takes over, the drops of what the function still holds (the outcome's inputs, the
/// renderer's handles). The caller's next [`teardown_step`] ends it, so a stop that stalls here
/// is named, not reported as "no step".
pub const RETURNING_STEP: &str = "dropping the machine's remaining state";

/// A teardown step that takes longer than this is printed (`-verbose`).
pub const SLOW_TEARDOWN_STEP: Duration = Duration::from_millis(250);

/// Marks the start of teardown step `what` (and so the end of the one before; `None` ends the
/// last). With `verbose`, a step that took over [`SLOW_TEARDOWN_STEP`] is printed.
pub fn teardown_step(what: Option<&str>, verbose: bool) {
    let mut t = TEARDOWN.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((prev, since)) = t.take()
        && verbose
        && since.elapsed() > SLOW_TEARDOWN_STEP
    {
        eprintln!("emu: teardown: {prev} took {} ms", since.elapsed().as_millis());
    }
    *t = what.map(|w| (w.to_owned(), Instant::now()));
}

/// The teardown step under way and how long it has run, if one is.
pub fn teardown_status() -> Option<(String, Duration)> {
    TEARDOWN.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map(|(w, since)| (w.clone(), since.elapsed()))
}

/// How long the threads of a machine that stopped, for whatever reason, get to end before
/// [`on_vcpu_overrun`]'s hook runs. They leave the guest in milliseconds and save nothing: what a stop
/// writes out (a disk's sync, a WAV's sizes) comes after them, with no limit here.
pub const VCPU_STOP_LIMIT: Duration = Duration::from_secs(10);

type OverrunHook = Box<dyn Fn(&StopReason) + Send + Sync>;

/// [`on_vcpu_overrun`]'s hook. One per process, as the machine is.
static VCPU_OVERRUN: OnceLock<OverrunHook> = OnceLock::new();

/// Sets what runs, on the machine's own thread, when one of its threads hasn't ended
/// [`VCPU_STOP_LIMIT`] after it stopped for the reason given ([`teardown_status`] names the thread).
/// It should end the process: the machine can't be released under that thread, so if it returns, or
/// none is set, the wait goes on. The first one set stays.
pub fn on_vcpu_overrun(hook: impl Fn(&StopReason) + Send + Sync + 'static) {
    let _ = VCPU_OVERRUN.set(Box::new(hook));
}

/// Waits for the `threads` of a machine that stopped for `reason`, up to [`VCPU_STOP_LIMIT`].
pub(crate) fn join_threads(threads: Vec<JoinHandle<()>>, reason: &StopReason, verbose: bool) {
    crate::vcpu::join_stopped(threads, VCPU_STOP_LIMIT, &|step| teardown_step(Some(step), verbose), &|_| {
        if let Some(hook) = VCPU_OVERRUN.get() {
            hook(reason);
        }
    });
}

/// How often the stop loop wakes on its own to look at the flag: a stop set without
/// [`request_stop`] costs at most this long, not a hang.
const STOP_BACKSTOP: Duration = Duration::from_secs(1);

/// Blocks until `cpus` stop: they power off, reset or fault, or a stop is requested.
/// [`request_stop`] wakes it at once; a bare `stop.store(true)` is seen within
/// [`STOP_BACKSTOP`]. Returns the reason and how many times the thread woke (for tests).
pub(crate) fn wait_for_stop(cpus: &Arc<Cpus>, stop: &AtomicBool) -> (StopReason, u32) {
    *RUNNING.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::downgrade(cpus));
    // A request made before the machine was published set the flag without reaching it. (The
    // mutex orders the two: either this sees the flag or `request_stop` saw the machine.)
    if stop.load(Ordering::SeqCst) {
        cpus.request_stop(StopReason::Requested);
    }
    let mut wakes = 0;
    let reason = loop {
        wakes += 1;
        if let Some(r) = cpus.wait_stop(STOP_BACKSTOP) {
            break r;
        }
        if stop.load(Ordering::SeqCst) {
            cpus.request_stop(StopReason::Requested);
        }
    };
    *RUNNING.lock().unwrap_or_else(PoisonError::into_inner) = None;
    (reason, wakes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::Bus;

    fn idle_cpus() -> Arc<Cpus> {
        Arc::new(Cpus::new(Bus::new(), 1, Arc::new(crate::vcpu::NoVcpus)))
    }

    #[test]
    fn the_gap_after_the_machine_is_a_named_step() {
        teardown_step(Some("releasing guest RAM"), false);
        teardown_step(Some(RETURNING_STEP), false);
        let (what, _) = teardown_status().expect("a step is under way");
        assert_eq!(what, RETURNING_STEP);
        teardown_step(None, false);
        assert!(teardown_status().is_none());
    }

    /// Serializes the tests that use the process-wide `RUNNING` slot.
    static RUNNING_SLOT: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn a_stop_request_wakes_the_idle_stop_loop() {
        let _slot = RUNNING_SLOT.lock().unwrap_or_else(|e| e.into_inner());
        let cpus = idle_cpus();
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn({
            let (cpus, stop) = (cpus.clone(), stop.clone());
            move || {
                let r = wait_for_stop(&cpus, &stop);
                tx.send(Instant::now()).expect("send");
                r
            }
        });
        // Idle for 300 ms: the old loop woke three times here; this one sleeps (its backstop is 1 s).
        std::thread::sleep(Duration::from_millis(300));
        assert!(rx.try_recv().is_err(), "still waiting");
        let asked = Instant::now();
        request_stop(&stop);
        let stopped = rx.recv_timeout(Duration::from_secs(5)).expect("stopped");
        let (reason, wakes) = waiter.join().expect("waiter");
        assert!(matches!(reason, StopReason::Requested), "{reason:?}");
        assert!(stopped.duration_since(asked) < Duration::from_millis(100), "took {:?}", stopped.duration_since(asked));
        assert_eq!(wakes, 1, "slept through the idle period");
        assert!(RUNNING.lock().expect("running").is_none(), "unpublished after stopping");
    }

    #[test]
    fn a_bare_flag_still_stops_within_the_backstop() {
        let _slot = RUNNING_SLOT.lock().unwrap_or_else(|e| e.into_inner());
        let cpus = idle_cpus();
        let stop = Arc::new(AtomicBool::new(false));
        let setter = stop.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            setter.store(true, Ordering::SeqCst);
            Instant::now()
        });
        let (reason, wakes) = wait_for_stop(&cpus, &stop);
        let took = t.join().expect("setter").elapsed();
        assert!(matches!(reason, StopReason::Requested), "{reason:?}");
        assert!(took <= STOP_BACKSTOP + Duration::from_millis(200), "took {took:?}");
        assert_eq!(wakes, 2, "one backstop wake");
    }

    #[test]
    fn stops_requested_before_the_loop_or_from_the_guest_still_end_it() {
        let _slot = RUNNING_SLOT.lock().unwrap_or_else(|e| e.into_inner());
        // Requested before the machine was published (between resets, say): seen at the start.
        let stop = AtomicBool::new(false);
        request_stop(&stop);
        let (reason, _) = wait_for_stop(&idle_cpus(), &stop);
        assert!(matches!(reason, StopReason::Requested), "{reason:?}");
        // The guest's own reset or power-off, with no stop requested: that reason, unchanged.
        let cpus = idle_cpus();
        let guest = cpus.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            guest.request_stop(StopReason::Reset);
        });
        let (reason, _) = wait_for_stop(&cpus, &AtomicBool::new(false));
        t.join().expect("guest");
        assert!(matches!(reason, StopReason::Reset), "{reason:?}");
        // A request with no machine running only sets the flag.
        let idle = AtomicBool::new(false);
        request_stop(&idle);
        assert!(idle.load(Ordering::SeqCst));
    }
}
