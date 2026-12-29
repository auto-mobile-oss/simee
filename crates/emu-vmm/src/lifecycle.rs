//! A machine's life in the process, whichever board it is: why it ended ([`Outcome`]), asking it to
//! stop ([`request_stop`]), its exit counters while it tears down and what the teardown is at.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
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
    let next = what.map(|w| (w.to_owned(), Instant::now()));
    // Printed without the lock: a stderr nobody reads must not stop the watcher from seeing the step.
    let ended = std::mem::replace(&mut *TEARDOWN.lock().unwrap_or_else(PoisonError::into_inner), next);
    if what == Some(RETURNING_STEP) {
        tell_coming_down(false);
    }
    if let Some((prev, since)) = ended
        && verbose
        && since.elapsed() > SLOW_TEARDOWN_STEP
    {
        eprintln!("emu: teardown: {prev} took {} ms", since.elapsed().as_millis());
    }
}

/// The teardown step under way and how long it has run, if one is.
pub fn teardown_status() -> Option<(String, Duration)> {
    TEARDOWN.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map(|(w, since)| (w.clone(), since.elapsed()))
}

type DiskHook = Box<dyn Fn(bool) + Send + Sync>;

/// [`on_disk_release`]'s hook. One per process, as the machine is.
static DISK_RELEASE: OnceLock<DiskHook> = OnceLock::new();

/// Sets what is told `true` as soon as a machine that stopped starts to come down, its disks still to be
/// written out, and `false` once it is down: on a slow drive that takes as long as it takes (#5616), and a
/// kill before the disks' turn would lose what they hold (#6042). The first one set stays.
pub fn on_disk_release(hook: impl Fn(bool) + Send + Sync + 'static) {
    let _ = DISK_RELEASE.set(Box::new(hook));
}

fn tell_coming_down(coming_down: bool) {
    if let Some(hook) = DISK_RELEASE.get() {
        hook(coming_down);
    }
}

/// Whether a stopped machine is writing its disks out.
pub fn writing_disks() -> bool {
    teardown_status().is_some_and(|(what, _)| !has_limit(&what))
}

/// How long one teardown step of a machine that stopped, for whatever reason, may take before
/// [`on_teardown_overrun`]'s hook runs. Healthy ones take milliseconds. A disk's release has no limit:
/// it writes out what the guest wrote (`has_limit`).
pub const TEARDOWN_STEP_LIMIT: Duration = Duration::from_secs(10);

/// How often the watcher looks at the step. It counts looks, not time, so a process that was
/// suspended meanwhile isn't late.
const WATCH_TICK: Duration = Duration::from_millis(100);

type OverrunHook = Box<dyn Fn(&StopReason) + Send + Sync>;

/// [`on_teardown_overrun`]'s hook. One per process, as the machine is.
static OVERRUN: OnceLock<OverrunHook> = OnceLock::new();

/// Sets what runs, on a thread of its own, when a machine that stopped for the reason given is stuck in
/// one teardown step for [`TEARDOWN_STEP_LIMIT`] ([`teardown_status`] names it). It should end the
/// process: the teardown waits on, since nothing can be released under a thread that still runs. The
/// first one set stays.
pub fn on_teardown_overrun(hook: impl Fn(&StopReason) + Send + Sync + 'static) {
    let _ = OVERRUN.set(Box::new(hook));
}

/// Whether teardown step `what` has a limit: any but a disk's release.
fn has_limit(what: &str) -> bool {
    !what.strip_prefix("releasing ").is_some_and(crate::bus::is_disk)
}

/// Begins the teardown of a machine that stopped for `reason` ([`on_disk_release`] is told), and holds it to
/// [`TEARDOWN_STEP_LIMIT`] a step, until the answer is dropped.
pub(crate) fn limit_teardown(reason: &StopReason) -> Sender<()> {
    tell_coming_down(true);
    let reason = reason.clone();
    let ticks = (TEARDOWN_STEP_LIMIT.as_millis() / WATCH_TICK.as_millis()) as u32;
    watch_teardown(ticks, move |_| {
        if let Some(hook) = OVERRUN.get() {
            hook(&reason);
        }
    })
}

/// Calls `overrun` with the first step seen under way for `ticks` looks in a row, until the answer is
/// dropped. A host that can't start the thread tears down without a limit.
pub(crate) fn watch_teardown(ticks: u32, overrun: impl FnOnce(&str) + Send + 'static) -> Sender<()> {
    let (watched, over) = channel::<()>();
    let _ = std::thread::Builder::new().name("teardown-watch".into()).spawn(move || {
        let (mut at, mut looks) = (None, 0);
        while over.recv_timeout(WATCH_TICK) == Err(RecvTimeoutError::Timeout) {
            let step = TEARDOWN.lock().unwrap_or_else(PoisonError::into_inner).clone();
            looks = if step == at { looks + 1 } else { 0 };
            at = step;
            if let Some((what, _)) = &at
                && has_limit(what)
                && looks >= ticks
            {
                return overrun(what);
            }
        }
    });
    watched
}

/// Joins the `threads` of a machine asked to stop, each a teardown step.
pub(crate) fn join_threads(threads: Vec<JoinHandle<()>>, verbose: bool) {
    for t in threads {
        teardown_step(Some(&format!("joining {}", t.thread().name().unwrap_or("a machine thread"))), verbose);
        let _ = t.join();
    }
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

    /// Serializes the tests that use the process-wide `TEARDOWN` step.
    static STEP_SLOT: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A vCPU thread that doesn't return is named while the stop still waits for it, and the wait ends
    /// only with the thread (#5170).
    #[test]
    fn a_machine_whose_vcpu_does_not_return_is_told_which_one() {
        let _slot = STEP_SLOT.lock().unwrap_or_else(|e| e.into_inner());
        let cpus = idle_cpus();
        let (go_on, held) = channel::<()>();
        let vcpu = {
            let cpus = cpus.clone();
            let body = move || {
                while !cpus.is_stopping() {
                    std::thread::yield_now();
                }
                let _ = held.recv();
            };
            std::thread::Builder::new().name("vcpu0".into()).spawn(body).expect("vcpu0")
        };
        let (named, stuck) = channel();
        let _watch = watch_teardown(2, move |step| {
            named.send(step.to_owned()).expect("the test listens");
            go_on.send(()).expect("the vCPU still waits");
        });
        cpus.request_stop(StopReason::Reset);
        join_threads(vec![vcpu], false);
        assert_eq!(stuck.try_recv().as_deref(), Ok("joining vcpu0"));
        teardown_step(None, false);
    }

    /// A disk's release may take as long as it needs; a device stuck after it may not.
    #[test]
    fn a_slow_disk_is_not_cut_off_and_a_stuck_device_is() {
        let _slot = STEP_SLOT.lock().unwrap_or_else(|e| e.into_inner());
        let (named, stuck) = channel();
        let watch = watch_teardown(2, move |step| drop(named.send(step.to_owned())));
        let name = |slot| crate::bus::region_name(crate::layout::virtio_slot_addr(slot));
        teardown_step(Some(&format!("releasing {}", name(crate::layout::slots::USERDATA))), false);
        assert!(stuck.recv_timeout(WATCH_TICK * 6).is_err(), "still writing");
        assert!(writing_disks());
        teardown_step(Some(&format!("releasing {}", name(crate::layout::slots::GPU))), false);
        assert_eq!(stuck.recv_timeout(Duration::from_secs(30)).as_deref(), Ok("releasing virtio-gpu"));
        assert!(!writing_disks());
        drop(watch);
        teardown_step(None, false);
    }

    #[test]
    fn whoever_waits_is_told_from_the_start_until_the_disks_are_written_out() {
        let _slot = STEP_SLOT.lock().unwrap_or_else(|e| e.into_inner());
        static TOLD: Mutex<Vec<bool>> = Mutex::new(Vec::new());
        on_disk_release(|writing| TOLD.lock().expect("told").push(writing));
        let told = || std::mem::take(&mut *TOLD.lock().expect("told"));
        let name = |slot| format!("releasing {}", crate::bus::region_name(crate::layout::virtio_slot_addr(slot)));
        use crate::layout::slots::{CACHE, GPU, USERDATA};
        let _limit = limit_teardown(&StopReason::Requested);
        assert_eq!(told(), [true], "before the first step: a kill now would lose what the disks hold");
        for step in ["stopping the vCPUs", &name(CACHE), &name(GPU), &name(USERDATA), "destroying the VM"] {
            teardown_step(Some(step), false);
        }
        assert_eq!(told(), Vec::<bool>::new());
        teardown_step(Some(RETURNING_STEP), false);
        teardown_step(None, false);
        assert_eq!(told(), [false]);
    }

    /// Once the machine is gone, nothing watches what the process does next.
    #[test]
    fn the_watch_ends_with_the_teardown() {
        let _slot = STEP_SLOT.lock().unwrap_or_else(|e| e.into_inner());
        let (named, stuck) = channel::<String>();
        drop(watch_teardown(u32::MAX, move |step| drop(named.send(step.to_owned()))));
        assert_eq!(stuck.recv_timeout(Duration::from_secs(30)), Err(RecvTimeoutError::Disconnected));
    }

    #[test]
    fn the_gap_after_the_machine_is_a_named_step() {
        let _slot = STEP_SLOT.lock().unwrap_or_else(|e| e.into_inner());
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
