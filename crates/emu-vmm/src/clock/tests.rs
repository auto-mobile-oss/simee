use std::collections::BTreeSet;
use std::sync::atomic::AtomicUsize;
use std::thread::JoinHandle;

use emu_proto::guest_time::Mode;

use super::*;

const SEC: u64 = 1_000_000_000;
const MS: u64 = 1_000_000;

/// The host counter in nanoseconds of real time; kicks are free (the fake guest checks the gate
/// every 50 µs); offsets programmed VM-wide are counted, and refused while `refuse` is set.
struct Host {
    origin: Instant,
    applied: AtomicUsize,
    refuse: AtomicBool,
}

impl ClockBackend for Host {
    fn host_ticks(&self) -> u64 {
        // Far from zero, as a real host's counter is.
        1_000 * SEC + self.origin.elapsed().as_nanos() as u64
    }
    fn freq_hz(&self) -> u64 {
        1_000_000_000
    }
    fn kick_all(&self) {}
    fn apply_offset(&self, _offset: u64) -> Result<(), String> {
        if self.refuse.load(Ordering::SeqCst) {
            return Err("refused".into());
        }
        self.applied.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

/// A one-vCPU guest: reads its counter every 50 µs, fires its timers (guest ticks) when the
/// counter reaches them, and notes any read that went backwards.
#[derive(Default)]
struct Guest {
    stop: AtomicBool,
    timers: Mutex<BTreeSet<u64>>,
    /// (deadline, the counter when it fired), in firing order.
    fired: Mutex<Vec<(u64, u64)>>,
    last: AtomicU64,
    reads: AtomicU64,
    backwards: AtomicBool,
}

impl Guest {
    fn now(&self) -> u64 {
        self.last.load(Ordering::SeqCst)
    }

    fn arm(&self, deadline: u64) {
        locked(&self.timers).insert(deadline);
    }
}

struct Rig {
    host: Arc<Host>,
    clock: Arc<GuestClock>,
    gate: Arc<Gate>,
    guest: Arc<Guest>,
    thread: Option<JoinHandle<()>>,
}

impl Rig {
    fn new() -> Rig {
        let host = Arc::new(Host { origin: Instant::now(), applied: AtomicUsize::new(0), refuse: AtomicBool::new(false) });
        let clock = Arc::new(GuestClock::new());
        let gate = clock.bind(host.clone(), 1);
        let guest = Arc::new(Guest::default());
        let thread = {
            let (gate, host, guest) = (gate.clone(), host.clone(), guest.clone());
            std::thread::spawn(move || {
                let mut seen = Seen::default();
                let mut offset = gate.offset();
                while !guest.stop.load(Ordering::SeqCst) {
                    let armed = locked(&guest.timers).first().copied();
                    if let Some(o) = gate.pass(0, &mut seen, || armed) {
                        offset = o;
                    }
                    let now = host.host_ticks().wrapping_sub(offset);
                    if now < guest.last.swap(now, Ordering::SeqCst) {
                        guest.backwards.store(true, Ordering::SeqCst);
                    }
                    guest.reads.fetch_add(1, Ordering::SeqCst);
                    let mut timers = locked(&guest.timers);
                    while let Some(&t) = timers.first().filter(|&&t| t <= now) {
                        timers.remove(&t);
                        locked(&guest.fired).push((t, now));
                    }
                    gate.publish(0, timers.first().copied());
                    drop(timers);
                    std::thread::sleep(Duration::from_micros(50));
                }
                gate.out(0);
            })
        };
        let rig = Rig { host, clock, gate, guest, thread: Some(thread) };
        rig.wait_for(|g| g.reads.load(Ordering::SeqCst) > 0);
        rig
    }

    fn wait_for(&self, cond: impl Fn(&Guest) -> bool) -> Duration {
        let start = Instant::now();
        while !cond(&self.guest) {
            assert!(start.elapsed() < Duration::from_secs(10), "timed out");
            std::thread::sleep(Duration::from_micros(200));
        }
        start.elapsed()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.guest.stop.store(true, Ordering::SeqCst);
        self.gate.stop();
        if let Some(t) = self.thread.take() {
            t.join().expect("the thread");
        }
        assert!(!self.guest.backwards.load(Ordering::SeqCst), "the guest's counter went backwards");
    }
}

#[test]
fn settled_needs_every_vcpu_that_ran_to_rearm_past_now() {
    assert!(settled(0, &[None, None], 10), "nothing ran");
    assert!(!settled(0b01, &[None, None], 10), "ran, said nothing yet");
    assert!(!settled(0b01, &[Some(Some(10)), None], 10), "still due");
    assert!(settled(0b01, &[Some(Some(11)), None], 10));
    assert!(settled(0b11, &[Some(Some(11)), Some(None)], 10), "a disarmed timer is settled");
}

#[test]
fn a_hold_waits_for_the_vcpu_and_a_release_hands_it_the_offset() {
    let gate = Arc::new(Gate::new(2, 5));
    let mut seen = Seen::default();
    assert_eq!(gate.pass(0, &mut seen, || None), Some(5), "the first pass programs the offset");
    assert_eq!(gate.pass(0, &mut seen, || None), None, "then nothing while nothing changes");
    // vCPU 0 is past the gate: a hold can't finish until it comes back.
    assert!(gate.hold(|| {}, Duration::from_millis(20)).is_err());
    let (g, t) = (
        gate.clone(),
        std::thread::spawn({
            let gate = gate.clone();
            move || {
                let mut seen = seen;
                std::thread::sleep(Duration::from_millis(5));
                gate.pass(0, &mut seen, || Some(77))
            }
        }),
    );
    g.hold(|| {}, HOLD_MAX).expect("held");
    assert_eq!(g.deadlines(), vec![Some(77), None], "said as it arrived");
    g.release(Some(9));
    assert_eq!(t.join().expect("the thread"), Some(9));
    assert_eq!(gate.offset(), 9);
}

#[test]
fn a_release_is_settled_only_once_the_vcpus_it_freed_report() {
    let gate = Arc::new(Gate::new(2, 0));
    gate.collect(true);
    let mut seen = Seen::default();
    gate.pass(0, &mut seen, || None);
    let t = std::thread::spawn({
        let gate = gate.clone();
        move || {
            // Arrives at the hold, then is released; says nothing more by itself. Wait for
            // the hold to be on, or the gate's fast path lets it through without arriving.
            while !gate.held.load(Ordering::SeqCst) {
                std::thread::yield_now();
            }
            gate.pass(0, &mut seen, || Some(5));
        }
    });
    gate.hold(|| {}, HOLD_MAX).expect("held");
    gate.release(None);
    // Whether or not vCPU 0 has passed yet, it was released to run: not settled until it says.
    assert!(!gate.settled(10));
    t.join().expect("the thread");
    assert!(!gate.settled(10));
    gate.publish(0, Some(10));
    assert!(!gate.settled(10), "still due at 10");
    gate.publish(0, Some(11));
    assert!(gate.settled(10), "vCPU 1 never ran: not waited for");
}

#[test]
fn a_stop_frees_held_vcpus_and_ends_holds() {
    let gate = Arc::new(Gate::new(1, 0));
    let mut seen = Seen::default();
    {
        let _leave = gate.leave_on_drop(0);
        gate.pass(0, &mut seen, || None);
        assert!(gate.hold(|| {}, Duration::from_millis(5)).is_err(), "past the gate");
    }
    gate.hold(|| {}, HOLD_MAX).expect("held");
    let t = std::thread::spawn({
        let gate = gate.clone();
        move || gate.pass(0, &mut seen, || None)
    });
    std::thread::sleep(Duration::from_millis(5));
    gate.stop();
    assert_eq!(t.join().expect("the thread"), None);
}

#[test]
fn an_unbound_clock_answers_through_the_model_and_applies_nothing() {
    let clock = GuestClock::new();
    assert!(!clock.status().applied);
    match clock.freeze() {
        Err(ClockError::NotApplied(s)) => assert_eq!(s.mode, Mode::Frozen(Rate::REAL)),
        other => panic!("{other:?}"),
    }
    let before = clock.status().guest_ns;
    match clock.step(3600 * SEC) {
        Err(ClockError::NotApplied(s)) => assert_eq!(s.guest_ns, before + 3600 * SEC),
        other => panic!("{other:?}"),
    }
    assert_eq!(clock.lead_ns(), 0, "the RTC follows the host while nothing applies the model");
    assert!(clock.status().to_line().ends_with("applied=no"));
    assert!(ClockError::NotApplied(clock.status()).to_string().starts_with("nothing was applied"));
}

#[test]
fn the_vtimer_is_the_gates_offset_once_bound_and_follows_a_change() {
    assert_eq!(GuestClock::new().vtimer(), None, "unbound: no offset is programmed");
    let rig = Rig::new();
    let (offset, freq) = rig.clock.vtimer().expect("bound");
    assert_eq!((offset, freq), (rig.gate.offset(), 1_000_000_000));
    rig.clock.step(3600 * SEC).expect("applied");
    let (stepped, _) = rig.clock.vtimer().expect("bound");
    assert_eq!(stepped, rig.gate.offset());
    assert_ne!(stepped, offset, "a step moves the guest's counter against the host's");
}

#[test]
fn a_frozen_guest_reads_no_time_passing_and_resumes_where_it_stopped() {
    let rig = Rig::new();
    let status = rig.clock.freeze().expect("applied");
    assert_eq!(status.mode, Mode::Frozen(Rate::REAL));
    assert!(status.applied);
    let (reads, read) = (rig.guest.reads.load(Ordering::SeqCst), rig.guest.now());
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(rig.guest.reads.load(Ordering::SeqCst), reads, "held: the guest runs nothing");
    assert_eq!(rig.clock.status().guest_ns, status.guest_ns, "frozen");
    assert!(status.guest_ns >= read);
    assert!(rig.clock.lead_ns() <= -50 * MS as i64, "the wall clock stays behind by the freeze");
    rig.clock.resume().expect("applied");
    rig.wait_for(|g| g.reads.load(Ordering::SeqCst) > reads + 2);
    let after = rig.guest.now();
    assert!(after >= status.guest_ns && after < status.guest_ns + 20 * MS, "{after} vs {}", status.guest_ns);
    assert!(rig.clock.is_plain());
}

#[test]
fn a_step_fires_the_timers_in_its_window_in_order_each_at_its_own_time() {
    let rig = Rig::new();
    let start = rig.guest.now();
    for t in [start + 1200 * SEC, start + 30 * SEC, start + 7200 * SEC] {
        rig.guest.arm(t);
    }
    // Let the guest say its armed timer before the step reads the deadlines.
    rig.clock.freeze().expect("applied");
    let began = Instant::now();
    let report = rig.clock.step(3600 * SEC).expect("applied");
    let took = began.elapsed();
    assert!(took < Duration::from_secs(1), "a 1 h step took {took:?}");
    let fired = locked(&rig.guest.fired).clone();
    assert_eq!(fired.iter().map(|f| f.0).collect::<Vec<_>>(), vec![start + 30 * SEC, start + 1200 * SEC]);
    for (deadline, at) in fired {
        assert!(at - deadline < 20 * MS, "fired {} ms late", (at - deadline) / MS);
    }
    assert_eq!(report.deadlines, 2);
    assert_eq!(report.substeps, 3);
    assert_eq!(report.status.mode, Mode::Frozen(Rate::REAL), "a frozen guest stays frozen");
    assert!(report.status.guest_ns >= start + 3600 * SEC);
    assert!(report.status.guest_ns < start + 3600 * SEC + 200 * MS);
    rig.clock.resume().expect("applied");
    rig.wait_for(|g| g.now() > report.status.guest_ns);
    assert!(locked(&rig.guest.timers).contains(&(start + 7200 * SEC)), "beyond the window: not fired");
}

#[test]
fn a_failed_step_on_a_frozen_guest_that_runs_on_is_not_frozen() {
    // #2717 review: a step whose offset can't be programmed releases the guest in real time; the
    // frozen flag a parked device's host feeds wait on has to say so, or they wait for a resume
    // that never comes.
    let rig = Rig::new();
    rig.clock.freeze().expect("applied");
    assert!(rig.clock.is_frozen());
    rig.host.refuse.store(true, Ordering::SeqCst);
    assert!(rig.clock.step(60 * SEC).is_err(), "the offset was refused");
    let reads = rig.guest.reads.load(Ordering::SeqCst);
    rig.wait_for(|g| g.reads.load(Ordering::SeqCst) > reads + 2);
    assert!(!rig.clock.is_frozen(), "the guest runs, so it isn't frozen");
    assert!(!rig.clock.wait_thawed(Duration::from_millis(1)));
}

#[test]
fn a_step_on_a_frozen_guest_leaves_it_frozen() {
    let rig = Rig::new();
    rig.clock.freeze().expect("applied");
    rig.clock.step(60 * SEC).expect("applied");
    assert!(rig.clock.is_frozen(), "still held, still frozen");
    rig.clock.resume().expect("applied");
    assert!(!rig.clock.is_frozen());
}

#[test]
fn a_step_while_running_runs_on_from_its_end() {
    let rig = Rig::new();
    let start = rig.guest.now();
    let report = rig.clock.step(60 * SEC).expect("applied");
    assert_eq!(report.status.mode, Mode::Running(Rate::REAL));
    rig.wait_for(|g| g.now() > start + 60 * SEC);
    assert!(rig.clock.is_plain());
    // The holds around the step cost the guest a few milliseconds.
    let lead = rig.clock.lead_ns();
    assert!(lead > (60 * SEC - 100 * MS) as i64 && lead <= (60 * SEC) as i64, "lead {lead}");
}

/// A guest with an alarm every `every` of its time that sleeps between them, until `stop`: the times it woke at, in ns since the start.
fn sleeper(rig: &Rig, every: u64, stop: &Arc<AtomicBool>) -> JoinHandle<Vec<u64>> {
    let (clock, guest, stop) = (rig.clock.clone(), rig.guest.clone(), stop.clone());
    let start = guest.now();
    let due = Arc::new(AtomicU64::new(start + every));
    let next = (due.clone(), guest.clone());
    clock.set_alarm(Box::new(move || Some(next.0.load(Ordering::SeqCst).saturating_sub(next.1.now()))));
    std::thread::spawn(move || {
        let mut woke = Vec::new();
        while !stop.load(Ordering::SeqCst) {
            clock.fell_asleep();
            while guest.now() < due.load(Ordering::SeqCst) && !stop.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_micros(100));
            }
            woke.push(guest.now() - start);
            due.store(guest.now() + every, Ordering::SeqCst);
            clock.woke();
            std::thread::sleep(Duration::from_millis(2));
        }
        woke
    })
}

#[test]
fn a_step_through_sleep_stops_at_each_alarm() {
    let rig = Rig::new();
    let stop = Arc::new(AtomicBool::new(false));
    let guest = sleeper(&rig, 1000 * SEC, &stop);
    let slept = rig.clock.step_asleep(3500 * SEC, Duration::from_secs(10)).expect("applied");
    stop.store(true, Ordering::SeqCst);
    let woke = guest.join().expect("the guest");
    assert_eq!(slept, Slept { naps: 4, left_ns: 0 });
    // The guest's own millisecond or so awake adds to each.
    for (n, at) in (1..).zip(&woke[..3]) {
        assert!((n * 1000 * SEC..(n * 1000 + 5) * SEC).contains(at), "alarm {n} at {at}");
    }
    let lead = rig.clock.lead_ns();
    assert!(lead > (3499 * SEC) as i64 && lead <= (3500 * SEC) as i64, "lead {lead}");
}

#[test]
fn alarms_close_together_fire_together() {
    let rig = Rig::new();
    let stop = Arc::new(AtomicBool::new(false));
    let guest = sleeper(&rig, SEC, &stop);
    let slept = rig.clock.step_asleep(3600 * SEC, Duration::from_secs(10)).expect("applied");
    stop.store(true, Ordering::SeqCst);
    guest.join().expect("the guest");
    assert_eq!(slept, Slept { naps: NAPS, left_ns: 0 });
}

#[test]
fn a_guest_that_stays_awake_is_left_the_rest_of_the_step() {
    let rig = Rig::new();
    let slept = rig.clock.step_asleep(3600 * SEC, Duration::from_millis(20)).expect("nothing to apply");
    assert_eq!(slept, Slept { naps: 0, left_ns: 3600 * SEC });
    assert_eq!(rig.clock.lead_ns(), 0);
}

/// Only the look at the alarm comes between the clock seeing the guest asleep and the jump: here it wakes just then.
#[test]
fn a_guest_that_wakes_before_the_jump_is_not_jumped() {
    let rig = Rig::new();
    let clock = rig.clock.clone();
    rig.clock.set_alarm(Box::new(move || {
        clock.woke();
        None
    }));
    rig.clock.fell_asleep();
    let slept = rig.clock.step_asleep(3600 * SEC, Duration::from_millis(20)).expect("applied");
    assert_eq!(slept, Slept { naps: 0, left_ns: 3600 * SEC });
    assert_eq!(rig.clock.lead_ns(), 0);
}

/// The x86 board's sleep: the vCPU that suspended the machine waits in the clock.
#[test]
fn the_cpu_that_sleeps_wakes_for_its_alarm_a_rouse_and_a_stop() {
    let clock = Arc::new(GuestClock::new());
    clock.allow_sleep();
    let gate = clock.bind(Arc::new(Still), 1);
    let mut seen = Seen::default();
    gate.pass(0, &mut seen, || None);
    let left = Arc::new(AtomicU64::new(u64::MAX));
    let alarm = left.clone();
    clock.set_alarm(Box::new(move || Some(alarm.load(Ordering::SeqCst)).filter(|&ns| ns != u64::MAX)));
    let stopping = Arc::new(AtomicBool::new(false));
    let wakes: [(&str, &dyn Fn()); 3] = [
        ("a rouse", &|| clock.rouse()),
        ("the alarm", &|| left.store(0, Ordering::SeqCst)),
        ("a stop", &|| stopping.store(true, Ordering::SeqCst)),
    ];
    for (why, wake) in wakes {
        left.store(u64::MAX, Ordering::SeqCst);
        let (c, s) = (clock.clone(), stopping.clone());
        let cpu = std::thread::spawn(move || c.sleep(0, || s.load(Ordering::SeqCst)));
        assert!(clock.wait_asleep(true, Duration::from_secs(10)), "{why}");
        // Out of the gate: a hold needs nobody to leave the guest.
        gate.hold(|| {}, Duration::ZERO).expect("held");
        gate.release(None);
        assert!(clock.is_asleep(), "{why}");
        wake();
        cpu.join().expect("awake");
        assert!(!clock.is_asleep(), "{why}");
        gate.hold(|| {}, Duration::ZERO).expect_err("it runs again");
    }
}

/// A step, a resume and another rate bring a sleeping guest's alarm closer: it looks again at once.
#[test]
fn a_change_of_the_clock_is_told_to_a_sleeping_guest() {
    type Change = fn(&GuestClock);
    let changes: [(&str, Change); 3] = [
        ("a step", |c| {
            c.step(SEC).expect("stepped");
        }),
        ("a resume", |c| {
            c.resume().expect("resumed");
        }),
        ("a rate", |c| {
            c.set_rate(Rate::parse("10").expect("a rate")).expect("set");
        }),
    ];
    for (what, change) in changes {
        let rig = Rig::new();
        let told = || rig.clock.sleep.told.load(Ordering::SeqCst);
        let before = told();
        change(&rig.clock);
        assert!(told() > before, "{what}");
    }
}

/// The guest is on its way to wake for its alarm: a step that went on would make it late.
#[test]
fn a_step_waits_for_a_guest_whose_alarm_is_due() {
    let rig = Rig::new();
    let due = Arc::new(AtomicBool::new(true));
    let next = due.clone();
    rig.clock.set_alarm(Box::new(move || next.load(Ordering::SeqCst).then_some(0)));
    rig.clock.fell_asleep();
    let clock = rig.clock.clone();
    let guest = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        let lead = clock.lead_ns();
        due.store(false, Ordering::SeqCst);
        clock.woke();
        lead
    });
    let slept = rig.clock.step_asleep(3600 * SEC, Duration::from_millis(200)).expect("nothing to apply");
    assert_eq!((guest.join().expect("the guest"), slept), (0, Slept { naps: 0, left_ns: 3600 * SEC }));
}

/// A counter that stands still, for a clock with no guest behind it.
struct Still;

impl ClockBackend for Still {
    fn host_ticks(&self) -> u64 {
        0
    }
    fn freq_hz(&self) -> u64 {
        SEC
    }
    fn kick_all(&self) {}
    fn apply_offset(&self, _: u64) -> Result<(), String> {
        Ok(())
    }
}

#[test]
fn only_a_sleeping_guest_is_roused() {
    let clock = GuestClock::new();
    assert!(!clock.may_sleep());
    clock.allow_sleep();
    assert!(clock.may_sleep() && !clock.is_asleep());
    clock.fell_asleep();
    assert!(!clock.take_rouse());
    assert!(clock.wait_asleep(true, Duration::ZERO) && !clock.wait_asleep(false, Duration::ZERO));
    clock.rouse();
    assert!(clock.take_rouse() && !clock.take_rouse(), "once");
    clock.woke();
    assert!(!clock.is_asleep());
    // A key pressed while the guest is falling asleep.
    clock.rouse();
    clock.fell_asleep();
    assert!(clock.take_rouse());
}

#[test]
fn a_fast_rate_fires_a_timer_in_a_tenth_of_the_time() {
    let rig = Rig::new();
    rig.clock.spawn_driver().expect("applied");
    rig.clock.set_rate(Rate::parse("10").expect("a rate")).expect("applied");
    let start = rig.guest.now();
    rig.guest.arm(start + 2 * SEC);
    let took = rig.wait_for(|g| !locked(&g.fired).is_empty());
    assert!(took > Duration::from_millis(150) && took < Duration::from_millis(1000), "2 s at 10x took {took:?}");
    rig.clock.set_rate(Rate::REAL).expect("applied");
    assert!(rig.clock.is_plain());
}

#[test]
fn a_slow_rate_holds_the_guest_for_part_of_each_quantum() {
    let rig = Rig::new();
    rig.clock.spawn_driver().expect("applied");
    rig.clock.set_rate(Rate::parse("0.5").expect("a rate")).expect("applied");
    let (host0, guest0) = (Instant::now(), rig.guest.now());
    std::thread::sleep(Duration::from_millis(400));
    let (host, guest) = (host0.elapsed().as_nanos() as u64, rig.guest.now() - guest0);
    assert!(guest > host / 4 && guest < host * 3 / 4, "guest {} ms in {} ms of host time", guest / MS, host / MS);
    rig.clock.resume().expect("applied");
    rig.clock.set_rate(Rate::REAL).expect("applied");
}

#[test]
fn timer_waits_follow_the_model() {
    let clock = GuestClock::new();
    let host = Arc::new(Host { origin: Instant::now(), applied: AtomicUsize::new(0), refuse: AtomicBool::new(false) });
    clock.bind(host.clone(), 0);
    let now = host.host_ticks();
    let offset = now; // the guest reads 0 now
    assert_eq!(clock.timer_wait(0, now, offset), TimerWait::Due);
    assert_eq!(clock.timer_wait(5 * MS, now, offset), TimerWait::After(Duration::from_millis(5)));
    clock.set_rate(Rate::parse("2").expect("a rate")).expect("applied");
    assert!(!clock.is_plain());
    match clock.timer_wait(SEC, host.host_ticks(), offset) {
        TimerWait::After(d) => assert!(d > Duration::from_millis(400) && d < Duration::from_millis(510), "{d:?}"),
        other => panic!("{other:?}"),
    }
    clock.freeze().expect("applied");
    assert_eq!(clock.timer_wait(SEC, host.host_ticks(), offset), TimerWait::Deferred, "a frozen guest's timer waits");
}

#[test]
fn a_vcpu_going_out_takes_its_deadline_with_it() {
    let gate = Gate::new(2, 0);
    gate.collect(true);
    gate.publish(0, Some(40));
    gate.publish(1, Some(50));
    gate.out(0);
    assert_eq!(gate.deadlines(), vec![None, Some(50)]);
}

#[test]
fn a_paired_clock_follows_the_counter_and_never_goes_back() {
    const HZ: u64 = 2_500_000_000;
    let mut c = PairedClock::default();
    c.held(5 * HZ, 5 * SEC + 40);
    assert_eq!(c.at(5 * HZ, HZ), 5 * SEC + 40, "frozen and resumed at once");
    assert_eq!(c.at(3605 * HZ, HZ), 3605 * SEC + 40, "stepped an hour");
    // Later holds read the clock a little off (it runs by the host's own rate): the pair they are
    // computed from stays the first, so thousands of them add no drift.
    for n in 1..=10_000u64 {
        let ticks = 3605 * HZ + n * HZ / 100;
        c.held(ticks, 3605 * SEC + 40 + n * 10 * MS - 300);
        assert_eq!(c.at(ticks, HZ), 3605 * SEC + 40 + n * 10 * MS);
    }
    // A clock that ran ahead of the counter waits for it rather than going back.
    c.held(4000 * HZ, 4001 * SEC);
    assert_eq!(c.at(4000 * HZ, HZ), 4001 * SEC);
    assert_eq!(c.at(4002 * HZ, HZ), 4002 * SEC + 40);
}

#[test]
fn an_unbound_clock_leads_by_nothing_and_binds_again() {
    let rig = Rig::new();
    rig.clock.step(3600 * SEC).expect("step");
    rig.clock.freeze().expect("freeze");
    assert!(rig.clock.lead_ns() > 0 && rig.clock.is_frozen());
    rig.clock.unbind();
    assert!(!rig.clock.is_frozen() && rig.clock.is_plain());
    let s = rig.clock.status();
    assert!(!s.applied && s.lead_ns.unsigned_abs() < SEC, "{s:?}");
    assert!(matches!(rig.clock.freeze(), Err(ClockError::NotApplied(_))));
    let gate = rig.clock.bind(rig.host.clone(), 1);
    assert_eq!(rig.clock.status().mode, Mode::Running(Rate::REAL));
    assert!(rig.clock.status().applied && !gate.is_collecting());
    // The rig's own vCPU waits at the gate it started with.
    rig.gate.release(None);
}

#[test]
fn a_vcpu_stopped_in_its_timer_interrupt_is_unarmed_even_after_it_settled() {
    let gate = Gate::new(1, 0);
    gate.collect(true);
    let mut seen = Seen::default();
    gate.pass(0, &mut seen, || None);
    // It re-armed its timer, which then fired again before the hold: no deadline, but one to come.
    gate.publish(0, Some(50));
    gate.publish(0, Some(90));
    assert!(gate.settled(60) && !gate.unarmed(60));
    assert!(gate.settled(60) && gate.unarmed(95), "fired, and not taken yet");
    // Held there: having nothing armed is not the same as having said so at a halt.
    let hold = |gate: &Gate, seen: &mut Seen| {
        std::thread::scope(|s| {
            s.spawn(|| gate.pass(0, seen, || None));
            gate.hold(|| {}, Duration::from_secs(5)).expect("hold");
            let unarmed = gate.unarmed(60);
            gate.release(None);
            unarmed
        })
    };
    gate.lock().held = true;
    gate.held.store(true, Ordering::SeqCst);
    assert!(hold(&gate, &mut seen));
    // At a WFI with its timer off it has none to come, and still hasn't when it is held there.
    gate.publish(0, None);
    assert!(gate.settled(60) && !gate.unarmed(60));
    gate.lock().held = true;
    gate.held.store(true, Ordering::SeqCst);
    assert!(!hold(&gate, &mut seen));
    // It woke and ran on, so what it said there no longer holds.
    gate.publish(0, None);
    gate.pass(0, &mut seen, || None);
    gate.lock().held = true;
    gate.held.store(true, Ordering::SeqCst);
    assert!(hold(&gate, &mut seen));
}
