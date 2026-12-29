//! The guest's clock under control (#187): freeze, resume, step and rate, realized by holding
//! the vCPUs out of the guest and programming their counter offset.
//!
//! - [`emu_proto::guest_time`] is the model: guest time as a function of host time, and what to
//!   program at each transition so the counter never goes backwards.
//! - [`Gate`] is what every vCPU thread passes before it enters the guest: it holds them while
//!   the clock changes, hands each the offset to program on its own thread, and collects their
//!   armed timer deadlines for a step.
//! - [`GuestClock`] runs commands through the model and the gate, and [`ClockBackend`] is what a
//!   hypervisor backend gives it: the host counter, a kick, and where a VM-wide offset goes.
//!
//! Every offset change happens with every vCPU held: KVM's `KVM_ARM_SET_COUNTER_OFFSET` refuses
//! while a vCPU ioctl runs (`EBUSY`), Hypervisor.framework's `hv_vcpu_set_vtimer_offset` only
//! works on the vCPU's own thread, and a vCPU still running at the old offset while another
//! runs at the new one would let a migrating task read time going backwards.
//!
//! A guest whose clock no command touched never waits at the gate: a vCPU's pass is two atomic
//! loads, and its timer waits compute as before (`GuestClock::is_plain`).
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use emu_proto::guest_time::{self, GuestTime, Rate, Release, Status, StepPlan};

/// How long a step lets the guest run after each sub-step to handle the timers that came due,
/// at most: until every vCPU that ran is idle again with its timer re-armed past the sub-step.
pub const SETTLE_MAX: Duration = Duration::from_millis(20);
/// How long a hold waits for every vCPU to leave the guest before giving up.
pub const HOLD_MAX: Duration = Duration::from_secs(1);
/// How often a hold kicks vCPUs again while it waits (a kick that lands just before a vCPU
/// enters the guest can be lost).
const REKICK: Duration = Duration::from_millis(1);
const SETTLE_POLL: Duration = Duration::from_micros(200);

/// What a hypervisor backend gives the clock. Each backend implements it once its vCPU loop
/// passes the [`Gate`] (`hv::Hypervisor::use_clock`):
///
/// - Hypervisor.framework: the host counter is `mach_absolute_time`'s, the kick is the wakers'
///   `wake_all`, and [`ClockBackend::apply_offset`] has nothing to do: each vCPU programs the
///   gate's offset with `hv_vcpu_set_vtimer_offset` on its own thread at its next pass.
/// - KVM on arm64 (not yet): the host counter is `CNTVCT_EL0` read on the host (the counter KVM's offset
///   is subtracted from), the kick is `Kicks::kick_running`, and `apply_offset` is the VM-wide
///   `KVM_ARM_SET_COUNTER_OFFSET` (`KVM_CAP_COUNTER_OFFSET`, Linux 6.4), which the gate calls
///   with every vCPU out of `KVM_RUN`. The vCPU loop passes the gate before each `KVM_RUN`
///   and reports its deadline from `KVM_REG_ARM_TIMER_CTL`/`_CVAL`; WFI stays in the kernel,
///   which reads the offset itself.
/// - KVM on x86 (`hv/kvm_x86.rs`): the host counter is the TSC. Each vCPU programs its own offset
///   (`KVM_VCPU_TSC_OFFSET`) and its armed deadline at its next pass; [`ClockBackend::apply_offset`]
///   moves the paravirtual clock they share ([`PairedClock`]).
pub trait ClockBackend: Send + Sync {
    /// The host counter the guest's counter is offset from, now.
    fn host_ticks(&self) -> u64;
    /// Its frequency.
    fn freq_hz(&self) -> u64;
    /// Forces every vCPU out of the guest and out of any host-side wait, to the gate.
    fn kick_all(&self);
    /// Programs `offset` for the whole VM, with every vCPU held.
    fn apply_offset(&self, offset: u64) -> Result<(), String>;
    /// The last vCPU was just held, with the guest's counter at `guest`.
    fn held(&self, guest: u64) {
        let _ = guest;
    }
    /// Has halted vCPUs say what their timers are armed for ([`Gate::publish`]), where a halt doesn't
    /// leave the guest by itself. Called over and over while a step waits for them.
    fn ask_timers(&self) {}
    /// Whether the host counter is the one the host's own monotonic clock is read from, so that
    /// [`GuestClock::vtimer`] places a guest time on it.
    fn times_the_host(&self) -> bool {
        true
    }
}

/// A second guest clock, in nanoseconds, kept beside the counter: x86's kvm-clock beside the TSC. It
/// is computed from the counter and one fixed pair of readings, so that however many changes there
/// are, the two don't drift apart.
#[derive(Debug, Default)]
pub struct PairedClock {
    base: Option<(u64, u64)>,
    floor: u64,
}

impl PairedClock {
    /// The vCPUs are held: the counter reads `ticks`, and the clock, read after it, `ns`.
    pub fn held(&mut self, ticks: u64, ns: u64) {
        self.base.get_or_insert((ticks, ns));
        self.floor = ns;
    }

    /// What the clock should read when the counter reads `ticks`: never less than it already did.
    pub fn at(&self, ticks: u64, freq_hz: u64) -> u64 {
        let Some((from, ns)) = self.base else { return self.floor };
        ns.saturating_add(guest_time::ticks_to_ns(ticks.saturating_sub(from), freq_hz)).max(self.floor)
    }
}

/// What vCPU threads pass before entering the guest. See the module docs.
pub struct Gate {
    /// Fast path: whether a hold is on, and the release epoch (bumped by every release).
    held: AtomicBool,
    epoch: AtomicU64,
    /// Whether a step is collecting the deadlines vCPUs publish at their WFIs.
    collecting: AtomicBool,
    state: Mutex<GateState>,
    cv: Condvar,
}

struct GateState {
    held: bool,
    stopping: bool,
    offset: u64,
    epoch: u64,
    /// vCPUs past the gate: in the guest or about to be.
    running: u64,
    /// vCPUs that passed since the last release.
    ran: u64,
    /// vCPUs waiting at the gate.
    waiting: u64,
    /// vCPUs that were waiting at the last release: they run next.
    expected: u64,
    /// What each vCPU said of its timer since the last release (`None`: nothing yet).
    published: Vec<Option<Option<u64>>>,
    /// vCPUs that said at a halt they have no timer armed, and haven't run since.
    off: u64,
    /// Each vCPU's armed deadline, as last said.
    deadlines: Vec<Option<u64>>,
}

/// Whether every vCPU in `vcpus` (those that ran since the last release, or were released to)
/// has said its timer is re-armed past `now` (or off) since: the guest handled the timers a
/// sub-step made due.
fn settled(vcpus: u64, published: &[Option<Option<u64>>], now: u64) -> bool {
    published.iter().enumerate().filter(|(i, _)| vcpus & (1 << i) != 0).all(|(_, p)| matches!(p, Some(d) if d.is_none_or(|d| d > now)))
}

/// A vCPU thread's own record of its passes: the epoch it last passed in.
#[derive(Clone, Copy, Debug)]
pub struct Seen(u64);

impl Default for Seen {
    fn default() -> Seen {
        Seen(u64::MAX)
    }
}

impl Gate {
    /// A gate for `cpus` vCPUs whose counter starts at `offset`.
    pub fn new(cpus: usize, offset: u64) -> Gate {
        assert!(cpus <= 64, "at most 64 vCPUs");
        Gate {
            held: AtomicBool::new(false),
            epoch: AtomicU64::new(0),
            collecting: AtomicBool::new(false),
            state: Mutex::new(GateState {
                held: false,
                stopping: false,
                offset,
                epoch: 0,
                running: 0,
                ran: 0,
                waiting: 0,
                expected: 0,
                published: vec![None; cpus],
                off: 0,
                deadlines: vec![None; cpus],
            }),
            cv: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, GateState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The counter offset vCPUs run with (or will, at their next pass).
    pub fn offset(&self) -> u64 {
        self.lock().offset
    }

    /// vCPU `idx`, before it enters the guest: waits while a hold is on (saying its armed
    /// timer, read by `deadline` on this thread, as it arrives) and returns the offset to
    /// program when it changed since its last pass. Returns at once on a stop.
    pub fn pass(&self, idx: usize, seen: &mut Seen, deadline: impl FnOnce() -> Option<u64>) -> Option<u64> {
        let passes = !self.held.load(Ordering::SeqCst) && self.epoch.load(Ordering::SeqCst) == seen.0;
        // While a step collects, a vCPU that goes on no longer stands by what it said at its last halt.
        if passes && !self.is_collecting() {
            return None;
        }
        let bit = 1u64 << idx;
        let mut deadline = Some(deadline);
        let mut s = self.lock();
        while s.held && !s.stopping {
            s.waiting |= bit;
            if s.running & bit != 0 {
                s.running &= !bit;
                if let Some(read) = deadline.take() {
                    let d = read();
                    s.deadlines[idx] = d;
                    // Nothing armed says nothing of a vCPU that may be about to arm its timer.
                    s.published[idx] = (d.is_some() || s.off & bit != 0).then_some(d);
                }
                self.cv.notify_all();
            }
            s = self.cv.wait(s).unwrap_or_else(PoisonError::into_inner);
        }
        s.waiting &= !bit;
        s.off &= !bit;
        if s.stopping {
            s.running &= !bit;
            self.cv.notify_all();
            return None;
        }
        s.running |= bit;
        s.ran |= bit;
        let changed = seen.0 != s.epoch;
        seen.0 = s.epoch;
        changed.then_some(s.offset)
    }

    /// Calls [`Gate::out`] for vCPU `idx` when dropped: hold it for as long as the vCPU's run loop
    /// runs, so an early return can't leave a hold waiting for it.
    pub fn leave_on_drop(&self, idx: usize) -> Leave<'_> {
        Leave { gate: self, idx }
    }

    /// vCPU `idx` stopped entering the guest (powered off, or its thread ends).
    pub fn out(&self, idx: usize) {
        let mut s = self.lock();
        s.running &= !(1 << idx);
        // A vCPU that is out arms no timer: a step must not stop at its stale deadline.
        s.deadlines[idx] = None;
        self.cv.notify_all();
    }

    /// vCPU `idx`, out since [`Gate::out`], goes on: waits while a hold is on. Its next [`Gate::pass`] hands it what changed.
    pub fn back(&self, idx: usize) {
        let mut s = self.lock();
        while s.held && !s.stopping {
            s = self.cv.wait(s).unwrap_or_else(PoisonError::into_inner);
        }
        if !s.stopping {
            s.running |= 1 << idx;
            s.ran |= 1 << idx;
        }
    }

    /// Whether a step wants [`Gate::publish`].
    pub fn is_collecting(&self) -> bool {
        self.collecting.load(Ordering::Relaxed)
    }

    /// vCPU `idx`'s armed timer deadline, said at a WFI (kept only while a step collects).
    pub fn publish(&self, idx: usize, deadline: Option<u64>) {
        if self.collecting.load(Ordering::Relaxed) {
            let mut s = self.lock();
            s.deadlines[idx] = deadline;
            s.published[idx] = Some(deadline);
            if deadline.is_none() {
                s.off |= 1 << idx;
            }
        }
    }

    /// Releases every vCPU waiting here and lets none wait again: the machine is stopping.
    pub fn stop(&self) {
        let mut s = self.lock();
        s.stopping = true;
        self.cv.notify_all();
    }

    /// Holds every vCPU at the gate: returns once none is past it, kicking them out of the guest
    /// meanwhile, or gives up (and releases) after `timeout`.
    pub fn hold(&self, kick: impl Fn(), timeout: Duration) -> Result<(), String> {
        let start = Instant::now();
        let mut s = self.lock();
        s.held = true;
        self.held.store(true, Ordering::SeqCst);
        loop {
            if s.running == 0 {
                return Ok(());
            }
            if s.stopping || start.elapsed() >= timeout {
                let running = s.running;
                s.held = false;
                self.held.store(false, Ordering::SeqCst);
                self.cv.notify_all();
                return Err(if s.stopping {
                    "the machine is stopping".into()
                } else {
                    format!("vCPUs {running:#x} didn't leave the guest within {} ms", timeout.as_millis())
                });
            }
            kick();
            s = self.cv.wait_timeout(s, REKICK).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    /// Lets held vCPUs run again, with `offset` from now on if given.
    pub fn release(&self, offset: Option<u64>) {
        let mut s = self.lock();
        if let Some(o) = offset {
            s.offset = o;
        }
        s.epoch = s.epoch.wrapping_add(1);
        s.ran = 0;
        s.expected = s.waiting;
        s.published.iter_mut().for_each(|p| *p = None);
        s.held = false;
        self.epoch.store(s.epoch, Ordering::SeqCst);
        self.held.store(false, Ordering::SeqCst);
        self.cv.notify_all();
    }

    fn collect(&self, on: bool) {
        self.collecting.store(on, Ordering::Relaxed);
    }

    /// Each vCPU's armed deadline, as last said.
    pub fn deadlines(&self) -> Vec<Option<u64>> {
        self.lock().deadlines.clone()
    }

    /// Whether a vCPU that ran since the last release was stopped with no timer armed, other than one
    /// that said at a WFI it has none: this one may be about to arm it, in its timer interrupt. A
    /// deadline not past `now` is one that fired and the guest hasn't got to yet.
    pub fn unarmed(&self, now: u64) -> bool {
        let s = self.lock();
        s.deadlines
            .iter()
            .enumerate()
            .any(|(i, d)| (s.ran | s.expected) & (1 << i) != 0 && d.is_none_or(|d| d <= now) && s.published[i] != Some(None))
    }

    /// Whether the guest has handled the timers due at `now`: every vCPU released or run since
    /// the last release has said its timer is re-armed past `now`, or off.
    pub fn settled(&self, now: u64) -> bool {
        let s = self.lock();
        settled(s.ran | s.expected, &s.published, now)
    }
}

/// See [`Gate::leave_on_drop`].
pub struct Leave<'a> {
    gate: &'a Gate,
    idx: usize,
}

impl Drop for Leave<'_> {
    fn drop(&mut self) {
        self.gate.out(self.idx);
    }
}

/// Why a clock command did nothing to the guest, or failed.
#[derive(Debug, PartialEq, Eq)]
pub enum ClockError {
    /// No hypervisor backend drives this clock (none in this build, or the guest isn't
    /// running): the model changed, as the status says, but the guest's clock didn't.
    NotApplied(Status),
    /// The vCPUs couldn't be held or the offset couldn't be programmed.
    Failed(String),
}

impl std::fmt::Display for ClockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClockError::NotApplied(s) => write!(
                f,
                "nothing was applied: no hypervisor clock drives this guest (Hypervisor.framework does, and simee's x86 board on KVM; arm64 KVM and simee's own x86-64 CPU don't); the model says {}",
                s.to_line()
            ),
            ClockError::Failed(why) => f.write_str(why),
        }
    }
}

/// What a step did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StepReport {
    /// Sub-steps taken: one per stop at a deadline, and the last to the target.
    pub substeps: u64,
    /// vCPU timer deadlines the step crossed, in the order they fired.
    pub deadlines: u64,
    pub status: Status,
}

/// What [`GuestClock::step_asleep`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slept {
    /// Times the guest slept on the way: it wakes for its alarms.
    pub naps: u64,
    /// What is left of the step, in nanoseconds: 0 unless the guest wouldn't sleep.
    pub left_ns: u64,
}

/// Most naps a step through sleep is cut into. Alarms closer together than that share of the step fire together, late, as Android's
/// own do while it dozes.
const NAPS: u64 = 16;
/// How often the guest's alarm is looked at once it is due ([`crate::devices::pl031`]'s watch, and some).
const ALARM_MAX: Duration = Duration::from_millis(500);
/// How long a guest whose alarm is due is waited for, on a busy host.
const WAKING_MAX: Duration = Duration::from_secs(5);

/// How long a vCPU's host-side WFI waits for its timer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimerWait {
    /// Due: back to the guest.
    Due,
    /// This much host time.
    After(Duration),
    /// Until an interrupt or the clock's next hold: frozen, or a jump will make it due.
    Deferred,
}

struct Bound {
    backend: Arc<dyn ClockBackend>,
    gate: Arc<Gate>,
}

/// One guest's clock: the model, and the backend and gate that apply it once bound.
pub struct GuestClock {
    /// Serializes commands and the rate driver's ticks.
    ops: Mutex<()>,
    model: Mutex<GuestTime>,
    bound: Mutex<Option<Arc<Bound>>>,
    /// The guest counter's value when the vCPUs were held, while they are.
    held_at: Mutex<Option<u64>>,
    /// Whether the model is plain real time ([`GuestTime::is_plain`]), read on every WFI.
    plain: AtomicBool,
    /// The bound counter's frequency, for the plain path's timer waits.
    freq_hz: AtomicU64,
    /// Wakes the rate driver after a change.
    driver: (Mutex<bool>, Condvar),
    /// Whether the driver thread runs.
    driving: AtomicBool,
    /// Whether guest time stands still with the vCPUs held (a bound `clock freeze`), and the
    /// signal a resume gives: what a host-side feed waits on so it doesn't queue events for a
    /// guest that can't read them ([`GuestClock::wait_thawed`]).
    frozen: (Mutex<bool>, Condvar),
    /// Host time when unbound: nanoseconds since this.
    origin: Instant,
    sleep: Slumber,
}

/// The guest's suspend to RAM: Linux stops `CLOCK_MONOTONIC` (Android's uptime) for as long, and takes the time that passed from the
/// counter when it wakes.
#[derive(Default)]
struct Slumber {
    /// The guest may suspend; otherwise it isn't told that it can.
    allowed: AtomicBool,
    asleep: Mutex<bool>,
    changed: Condvar,
    /// How often [`GuestClock::sleep`] was told to look again; written under `asleep`.
    told: AtomicU64,
    /// When someone last wanted the guest awake.
    roused: Mutex<Option<Instant>>,
    /// The guest's input devices.
    inputs: Mutex<Vec<Weak<Unread>>>,
    /// How far the RTC's next alarm is, in nanoseconds of guest time (`None`: none set).
    alarm: Mutex<Option<NextAlarm>>,
}

/// Whether an input device has something for the guest that came after its driver was suspended: nobody reads it until the guest wakes.
#[derive(Debug, Default)]
pub struct Unread {
    away: AtomicBool,
    came: AtomicBool,
}

impl Unread {
    /// The driver takes its queue away. Call before the device stops filling it.
    pub(crate) fn driver_gone(&self) {
        self.came.store(false, Ordering::SeqCst);
        self.away.store(true, Ordering::SeqCst);
    }

    /// The driver is back, and reads what waits.
    pub(crate) fn driver_back(&self) {
        self.away.store(false, Ordering::SeqCst);
    }

    /// Input was queued. Call before [`GuestClock::rouse`].
    pub(crate) fn queued(&self) {
        if self.away.load(Ordering::SeqCst) {
            self.came.store(true, Ordering::SeqCst);
        }
    }

    /// Whether something waits, said once: a driver that is gone for good mustn't keep the guest awake.
    fn take(&self) -> bool {
        self.came.swap(false, Ordering::SeqCst) && self.away.load(Ordering::SeqCst)
    }
}

/// See [`GuestClock::set_alarm`].
pub type NextAlarm = Box<dyn Fn() -> Option<u64> + Send>;

impl Default for GuestClock {
    fn default() -> GuestClock {
        GuestClock::new()
    }
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl GuestClock {
    /// An unbound clock: it answers through the model (in host nanoseconds) and applies nothing
    /// until a backend binds it.
    pub fn new() -> GuestClock {
        GuestClock {
            ops: Mutex::new(()),
            model: Mutex::new(GuestTime::new(1_000_000_000, 0, 0)),
            bound: Mutex::new(None),
            held_at: Mutex::new(None),
            plain: AtomicBool::new(true),
            freq_hz: AtomicU64::new(1_000_000_000),
            driver: (Mutex::new(false), Condvar::new()),
            driving: AtomicBool::new(false),
            frozen: (Mutex::new(false), Condvar::new()),
            origin: Instant::now(),
            sleep: Slumber::default(),
        }
    }

    /// Lets the guest suspend to RAM. Call before it boots: Linux asks once.
    pub fn allow_sleep(&self) {
        self.sleep.allowed.store(true, Ordering::SeqCst);
    }

    pub fn may_sleep(&self) -> bool {
        self.sleep.allowed.load(Ordering::SeqCst)
    }

    pub fn is_asleep(&self) -> bool {
        *locked(&self.sleep.asleep)
    }

    /// The guest suspended: its last vCPU says so, and [`GuestClock::woke`] when it starts again.
    pub fn fell_asleep(&self) {
        /// More than Linux takes from suspending its drivers to the sleep itself.
        const FALLING_ASLEEP: Duration = Duration::from_secs(1);
        let mut unread = false;
        locked(&self.sleep.inputs).retain(|input| {
            input.upgrade().is_some_and(|input| {
                unread |= input.take();
                true
            })
        });
        // However long the rest of the suspend took, input that the guest hasn't read wakes it.
        if !unread {
            locked(&self.sleep.roused).take_if(|at| at.elapsed() >= FALLING_ASLEEP);
        }
        self.set_asleep(true);
    }

    pub fn woke(&self) {
        self.set_asleep(false);
    }

    /// `input` wakes the guest with what it couldn't read before it slept.
    pub(crate) fn wake_for(&self, input: &Arc<Unread>) {
        locked(&self.sleep.inputs).push(Arc::downgrade(input));
    }

    /// Has [`GuestClock::sleep`] look again.
    pub(crate) fn tell_sleeper(&self) {
        let _asleep = locked(&self.sleep.asleep);
        self.sleep.told.fetch_add(1, Ordering::SeqCst);
        self.sleep.changed.notify_all();
    }

    fn set_asleep(&self, now: bool) {
        *locked(&self.sleep.asleep) = now;
        self.sleep.changed.notify_all();
    }

    /// Wakes the guest if it sleeps, as the power key does a phone: what the host has for it (input) can't reach it otherwise, since the
    /// drivers are suspended too. A guest just about to sleep wakes again at once: its drivers were suspended first.
    pub fn rouse(&self) {
        if !self.may_sleep() {
            return;
        }
        *locked(&self.sleep.roused) = Some(Instant::now());
        self.tell_sleeper();
        if self.is_asleep()
            && let Some(b) = self.bound()
        {
            b.backend.kick_all();
        }
    }

    /// Whether a sleeping guest is wanted awake ([`GuestClock::rouse`]), by a call since it fell asleep or while it was about to.
    pub fn take_rouse(&self) -> bool {
        locked(&self.sleep.roused).take().is_some()
    }

    /// The guest's last vCPU, `idx`, suspended the machine on a board whose alarm can't wake it by itself: waits until the alarm is due,
    /// someone rouses the guest ([`GuestClock::rouse`]) or `stopping` says so. The vCPU is out of the clock's gate meanwhile.
    pub fn sleep(&self, idx: usize, stopping: impl Fn() -> bool) {
        /// What a stop that nobody told of costs at most.
        const LOOK: Duration = Duration::from_secs(1);
        /// For an alarm that stays just ahead: the guest's clock is frozen.
        const LEAST: Duration = Duration::from_millis(1);
        let gate = self.bound().map(|b| b.gate.clone());
        if let Some(gate) = &gate {
            gate.out(idx);
        }
        self.fell_asleep();
        loop {
            // Before the look at what wakes it: what changes after that is told.
            let told = self.sleep.told.load(Ordering::SeqCst);
            if stopping() || self.take_rouse() {
                break;
            }
            let alarm = locked(&self.sleep.alarm).as_ref().and_then(|next| next());
            if alarm == Some(0) {
                break;
            }
            let wait = alarm.map_or(LOOK, |ns| Duration::from_nanos(ns).clamp(LEAST, LOOK));
            let asleep = locked(&self.sleep.asleep);
            if self.sleep.told.load(Ordering::SeqCst) == told {
                drop(self.sleep.changed.wait_timeout(asleep, wait));
            }
        }
        self.woke();
        if let Some(gate) = &gate {
            gate.back(idx);
        }
    }

    /// `next` says how far the alarm is that wakes the guest.
    pub fn set_alarm(&self, next: NextAlarm) {
        *locked(&self.sleep.alarm) = Some(next);
    }

    /// Waits until the guest sleeps, or is awake, at most `limit`; whether it is.
    pub fn wait_asleep(&self, asleep: bool, limit: Duration) -> bool {
        let now = locked(&self.sleep.asleep);
        let (now, _) = self.sleep.changed.wait_timeout_while(now, limit, |now| *now != asleep).unwrap_or_else(PoisonError::into_inner);
        *now == asleep
    }

    /// Binds the clock to a guest about to boot on `backend` with `cpus` vCPUs: real time,
    /// the counter starting at zero now. Returns the gate its vCPU threads pass. A reboot binds
    /// again, starting over.
    pub fn bind(&self, backend: Arc<dyn ClockBackend>, cpus: usize) -> Arc<Gate> {
        let _ops = locked(&self.ops);
        let now = backend.host_ticks();
        let gate = Arc::new(Gate::new(cpus, now));
        *locked(&self.model) = GuestTime::new(backend.freq_hz(), now, now);
        self.freq_hz.store(backend.freq_hz(), Ordering::SeqCst);
        *locked(&self.held_at) = None;
        self.plain.store(true, Ordering::SeqCst);
        *locked(&self.bound) = Some(Arc::new(Bound { backend, gate: gate.clone() }));
        self.set_frozen(false);
        gate
    }

    /// Whether guest time stands still and the vCPUs are held (`clock freeze` on a bound clock),
    /// so the guest runs nothing. An unbound clock's freeze applies nothing: never frozen.
    pub fn is_frozen(&self) -> bool {
        *locked(&self.frozen.0)
    }

    /// Waits while the guest is frozen, at most `limit`; returns whether it still is. A host-side
    /// feed calls it instead of queuing events the guest would only read, stale, at its resume.
    pub fn wait_thawed(&self, limit: Duration) -> bool {
        let frozen = locked(&self.frozen.0);
        let (frozen, _) = self.frozen.1.wait_timeout_while(frozen, limit, |f| *f).unwrap_or_else(PoisonError::into_inner);
        *frozen
    }

    /// Leaves the guest the clock was bound to, whose vCPUs are gone or about to be: real time again,
    /// led by nothing, until the next [`GuestClock::bind`].
    pub fn unbind(&self) {
        let _ops = locked(&self.ops);
        *locked(&self.bound) = None;
        *locked(&self.model) = GuestTime::new(1_000_000_000, 0, 0);
        self.freq_hz.store(1_000_000_000, Ordering::SeqCst);
        *locked(&self.held_at) = None;
        self.plain.store(true, Ordering::SeqCst);
        self.set_frozen(false);
    }

    fn set_frozen(&self, now: bool) {
        let mut frozen = locked(&self.frozen.0);
        if *frozen != now {
            *frozen = now;
            self.frozen.1.notify_all();
        }
    }

    /// Whether a hypervisor follows this clock, so that its commands reach a guest.
    pub fn is_bound(&self) -> bool {
        self.bound().is_some()
    }

    fn bound(&self) -> Option<Arc<Bound>> {
        locked(&self.bound).clone()
    }

    fn host_now(&self, bound: Option<&Bound>) -> u64 {
        match bound {
            Some(b) => b.backend.host_ticks(),
            None => self.origin.elapsed().as_nanos() as u64,
        }
    }

    /// Whether guest time is plain real time: a vCPU computes its timer wait from its offset.
    pub fn is_plain(&self) -> bool {
        self.plain.load(Ordering::SeqCst)
    }

    pub fn status(&self) -> Status {
        let b = self.bound();
        let host = self.host_now(b.as_deref());
        locked(&self.model).status(host, b.is_some())
    }

    /// The counter offset the vCPUs run with (`host_ticks = CNTVCT + offset`, or will at their
    /// next pass) and the counter's frequency, for the console's `clock vtimer` (#1043): what a
    /// recorder maps a guest counter reading onto the host's clock with. `None` while unbound
    /// (arm64 KVM and simee's own x86-64 CPU program no offset), and on x86, whose TSC isn't the host's
    /// monotonic clock.
    pub fn vtimer(&self) -> Option<(u64, u64)> {
        let b = self.bound().filter(|b| b.backend.times_the_host())?;
        Some((b.gate.offset(), b.backend.freq_hz()))
    }

    /// How far the guest's time leads the host's since boot, in nanoseconds; 0 while nothing
    /// applies the model (the guest's clock is the host's then).
    pub fn lead_ns(&self) -> i64 {
        match self.bound() {
            Some(b) => locked(&self.model).lead_ns(b.backend.host_ticks()),
            None => 0,
        }
    }

    pub fn freeze(&self) -> Result<Status, ClockError> {
        self.change(|m, host, floor| m.freeze(host, floor))
    }

    pub fn resume(&self) -> Result<Status, ClockError> {
        self.change(|m, host, _| m.resume(host))
    }

    pub fn set_rate(&self, rate: Rate) -> Result<Status, ClockError> {
        self.change(|m, host, floor| m.set_rate(rate, host, floor))
    }

    /// Runs `f` over the model with the vCPUs held (`floor`: the counter's value then), then
    /// releases them if the model lets them run.
    fn change(&self, f: impl FnOnce(&mut GuestTime, u64, u64)) -> Result<Status, ClockError> {
        let _ops = locked(&self.ops);
        let Some(b) = self.bound() else {
            let host = self.host_now(None);
            let mut m = locked(&self.model);
            let floor = m.guest_at(host);
            f(&mut m, host, floor);
            return Err(ClockError::NotApplied(m.status(host, false)));
        };
        let floor = self.hold(&b)?;
        let frozen = {
            let mut m = locked(&self.model);
            f(&mut m, b.backend.host_ticks(), floor);
            self.plain.store(m.is_plain(), Ordering::SeqCst);
            matches!(m.mode(), guest_time::Mode::Frozen(_))
        };
        // A release that failed ran the guest on in real time: not frozen.
        let released = self.try_release(&b);
        // A sleeping guest's alarm may be nearer in real time now, or due.
        self.tell_sleeper();
        self.set_frozen(frozen && released.is_ok());
        released?;
        self.wake_driver();
        Ok(self.status())
    }

    /// Holds the vCPUs if they aren't held; the guest counter's value when the last one left.
    fn hold(&self, b: &Bound) -> Result<u64, ClockError> {
        let mut held = locked(&self.held_at);
        if let Some(v) = *held {
            return Ok(v);
        }
        b.gate.hold(|| b.backend.kick_all(), HOLD_MAX).map_err(ClockError::Failed)?;
        let v = b.backend.host_ticks().wrapping_sub(b.gate.offset());
        b.backend.held(v);
        *held = Some(v);
        Ok(v)
    }

    /// Releases held vCPUs if the model lets them run now; otherwise the host time to try again
    /// (`None`: frozen, or not held).
    fn try_release(&self, b: &Bound) -> Result<Option<u64>, ClockError> {
        let mut held = locked(&self.held_at);
        let Some(at) = *held else { return Ok(None) };
        let host = b.backend.host_ticks();
        let release = locked(&self.model).release(host, at);
        match release {
            Release::Now { offset } => {
                let applied = b.backend.apply_offset(offset);
                if let Err(why) = applied {
                    // Run on at the old offset, real time: the guest's clock never stops for good.
                    let old = b.gate.offset();
                    locked(&self.model).rebase(host, old);
                    self.plain.store(true, Ordering::SeqCst);
                    b.gate.release(None);
                    *held = None;
                    return Err(ClockError::Failed(format!("programming the counter offset: {why}")));
                }
                b.gate.release(Some(offset));
                *held = None;
                Ok(None)
            }
            Release::At(when) => Ok(Some(when)),
            Release::Frozen => Ok(None),
        }
    }

    /// Moves guest time forward by `ns`, stopping at each vCPU timer deadline in the window so
    /// they fire in order, each at its own time ([`StepPlan`]). Frozen time stays frozen at the
    /// end; running time runs on from there.
    pub fn step(&self, ns: u64) -> Result<StepReport, ClockError> {
        let _ops = locked(&self.ops);
        let Some(b) = self.bound() else {
            let host = self.host_now(None);
            let mut m = locked(&self.model);
            let (floor, ticks) = (m.guest_at(host), m.ns_to_ticks(ns));
            m.advance(ticks, host, floor);
            return Err(ClockError::NotApplied(m.status(host, false)));
        };
        let floor = self.hold(&b)?;
        let (was_frozen, plan) = {
            let mut m = locked(&self.model);
            let host = b.backend.host_ticks();
            let was_frozen = matches!(m.mode(), guest_time::Mode::Frozen(_));
            m.freeze(host, floor);
            self.plain.store(false, Ordering::SeqCst);
            (was_frozen, StepPlan::new(m.guest_at(host), m.ns_to_ticks(ns)))
        };
        b.gate.collect(true);
        let result = self.substeps(&b, &plan);
        b.gate.collect(false);
        let result = result.and_then(|counts| {
            if !was_frozen {
                locked(&self.model).resume(b.backend.host_ticks());
                self.try_release(&b)?;
            }
            Ok(counts)
        });
        // A failed step may have run the guest on in real time (a release whose offset couldn't
        // be programmed, a hold that timed out): frozen is what holds now, not what held before.
        self.sync_frozen();
        self.tell_sleeper();
        let (substeps, deadlines) = result?;
        self.plain.store(locked(&self.model).is_plain(), Ordering::SeqCst);
        self.wake_driver();
        Ok(StepReport { substeps, deadlines, status: self.status() })
    }

    /// Moves guest time forward by `ns` while the guest sleeps, so its uptime stays where it is: to its next alarm, which wakes it, and
    /// on from there once it sleeps again. Waits up to `patience` for it to fall asleep each time, and gives up when it doesn't
    /// (the screen is on, or an app holds a wake lock).
    pub fn step_asleep(&self, ns: u64, patience: Duration) -> Result<Slept, ClockError> {
        let mut slept = Slept { naps: 0, left_ns: ns };
        if self.is_frozen() {
            return Ok(slept);
        }
        while slept.left_ns > 0 && self.wait_asleep(true, patience) {
            let alarm = locked(&self.sleep.alarm).as_ref().and_then(|next| next()).unwrap_or(u64::MAX);
            // About to wake for it: time that passes now would make it late.
            if alarm == 0 && self.wait_asleep(false, WAKING_MAX) {
                continue;
            }
            let jump = alarm.max(ns / NAPS).min(slept.left_ns);
            let mut asleep = false;
            self.change(|m, host, floor| {
                // With the vCPUs held: a guest that sleeps now runs nothing before the jump is done, and one that woke since must not
                // see it.
                asleep = self.is_asleep();
                if asleep {
                    let ticks = m.ns_to_ticks(jump);
                    m.advance(ticks, host, floor);
                }
            })?;
            if !asleep {
                continue;
            }
            slept.naps += 1;
            slept.left_ns -= jump;
            if alarm <= jump {
                self.wait_asleep(false, ALARM_MAX);
            }
        }
        Ok(slept)
    }

    /// Sets the frozen flag from the model and the gate: frozen time with the vCPUs held.
    fn sync_frozen(&self) {
        // The model's guard drops before `held_at` is locked (`try_release` takes `held_at` first).
        let frozen_time = matches!(locked(&self.model).mode(), guest_time::Mode::Frozen(_));
        let frozen = frozen_time && locked(&self.held_at).is_some();
        self.set_frozen(frozen);
    }

    /// A step's sub-steps, from frozen time and back to it.
    fn substeps(&self, b: &Bound, plan: &StepPlan) -> Result<(u64, u64), ClockError> {
        let (mut substeps, mut crossed) = (0, 0);
        loop {
            let host = b.backend.host_ticks();
            let now = locked(&self.model).guest_at(host);
            let deadlines = b.gate.deadlines();
            let Some(stop) = plan.next(now, &deadlines, b.gate.unarmed(now)) else { break };
            substeps += 1;
            crossed += guest_time::due_in(&deadlines, now, stop).len() as u64;
            {
                let mut m = locked(&self.model);
                m.advance(stop - now, host, now);
                m.resume(host);
            }
            self.try_release(b)?;
            let start = Instant::now();
            while !b.gate.settled(stop) && start.elapsed() < SETTLE_MAX {
                b.backend.ask_timers();
                std::thread::sleep(SETTLE_POLL);
            }
            let floor = self.hold(b)?;
            locked(&self.model).freeze(b.backend.host_ticks(), floor);
        }
        Ok((substeps, crossed))
    }

    /// The rate driver's work at host time now: holds the vCPUs for a slow rate's held part of
    /// a quantum, releases them after it, and applies a fast rate's jump. Returns the host time
    /// of its next work (`None`: none until the next command).
    pub fn tick(&self) -> Option<u64> {
        let _ops = locked(&self.ops);
        let b = self.bound()?;
        let host = b.backend.host_ticks();
        let (plain, frozen, holds, behind, next) = {
            let m = locked(&self.model);
            let realized = host.wrapping_sub(b.gate.offset());
            (
                m.is_plain(),
                matches!(m.mode(), guest_time::Mode::Frozen(_)),
                m.holds_at(host),
                m.guest_at(host) > realized,
                m.next_change(host),
            )
        };
        let held = locked(&self.held_at).is_some();
        if frozen || plain && !held {
            return None;
        }
        let outcome = if holds {
            self.hold(&b).map(|_| None)
        } else if held || behind {
            self.hold(&b).and_then(|_| self.try_release(&b))
        } else {
            Ok(None)
        };
        match outcome {
            Ok(retry) => [retry, next].into_iter().flatten().min(),
            Err(e) => {
                eprintln!("emu: guest clock: {e}");
                next
            }
        }
    }

    fn wake_driver(&self) {
        *locked(&self.driver.0) = true;
        self.driver.1.notify_all();
    }

    /// Runs [`GuestClock::tick`] on its own thread whenever the schedule asks, for the life of
    /// the process (a second call, after a reboot binds again, does nothing). Idle (no wakeups)
    /// while guest time is plain or frozen.
    pub fn spawn_driver(self: &Arc<Self>) -> std::io::Result<()> {
        if self.driving.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        let clock = self.clone();
        std::thread::Builder::new().name("guest-clock".into()).spawn(move || {
            loop {
                let next = clock.tick();
                let wait = next.and_then(|at| {
                    let b = clock.bound()?;
                    let ticks = at.saturating_sub(b.backend.host_ticks());
                    Some(Duration::from_nanos(locked(&clock.model).ticks_to_ns(ticks)))
                });
                let mut woke = locked(&clock.driver.0);
                if !*woke {
                    woke = match wait {
                        Some(d) => clock.driver.1.wait_timeout(woke, d).unwrap_or_else(PoisonError::into_inner).0,
                        None => clock.driver.1.wait(woke).unwrap_or_else(PoisonError::into_inner),
                    };
                }
                *woke = false;
            }
        })?;
        Ok(())
    }

    /// How long a vCPU running at `offset` waits in a host-side WFI at host time `host` for its
    /// timer deadline `cval`.
    pub fn timer_wait(&self, cval: u64, host: u64, offset: u64) -> TimerWait {
        let realized = host.wrapping_sub(offset);
        if cval <= realized {
            return TimerWait::Due;
        }
        if self.is_plain() {
            let ns = guest_time::ticks_to_ns(cval - realized, self.freq_hz.load(Ordering::Relaxed));
            return TimerWait::After(Duration::from_nanos(ns));
        }
        let m = locked(&self.model);
        match m.host_reaching(cval, host) {
            Some(at) if at > host => TimerWait::After(Duration::from_nanos(m.ticks_to_ns(at - host))),
            _ => TimerWait::Deferred,
        }
    }
}

#[cfg(test)]
mod tests;
