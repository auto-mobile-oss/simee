use super::*;

const STAT: &str = "4321 (com.example.app) S 310 310 0 0 -1 1077936448 2000 0 0 0 120 30 0 0 20 0 28 0 5000 1 2 3\n";

fn poll(state: char, run_ms: u64, slices: u64, idle_wait: Option<bool>) -> Poll {
    Poll {
        stat: Stat { tid: 4321, comm: "main".into(), state },
        sched: Sched { run_ns: run_ms * 1_000_000, wait_ns: 0, slices },
        idle_wait,
        frozen: false,
    }
}

#[test]
fn stat_and_schedstat_parse_even_with_a_hostile_name() {
    let s = parse_stat(STAT).expect("stat");
    assert_eq!((s.tid, s.comm.as_str(), s.state), (4321, "com.example.app", 'S'));
    let odd = parse_stat("7 (a) b (c)) D 1 2").expect("odd name");
    assert_eq!((odd.comm.as_str(), odd.state), ("a) b (c)", 'D'));
    assert_eq!(parse_stat("garbage"), None);
    assert_eq!(parse_stat("x (n) S"), None, "tid is a number");
    assert_eq!(parse_schedstat("123456 789 42\n"), Some(Sched { run_ns: 123_456, wait_ns: 789, slices: 42 }));
    assert_eq!(parse_schedstat("1 2"), None);
    assert_eq!(parse_schedstat(""), None);
}

#[test]
fn a_wait_channel_is_idle_only_when_it_is_epoll() {
    assert_eq!(idle_wchan("do_epoll_wait\n"), Some(true));
    assert_eq!(idle_wchan("ep_poll"), Some(true));
    assert_eq!(idle_wchan("futex_wait_queue_me"), Some(false));
    assert_eq!(idle_wchan("0"), None, "hidden by kptr_restrict");
    assert_eq!(idle_wchan(""), None);
}

#[test]
fn the_script_output_is_split_into_its_sections() {
    let out = format!("==stat\n{STAT}==schedstat\n5000000 100 7\n==wchan\nfutex_wait_queue\n==frozen\n0\n\n");
    let Read::Thread(p) = parse_poll(&out) else { panic!("{:?}", parse_poll(&out)) };
    assert_eq!((p.stat.state, p.sched.slices, p.idle_wait, p.frozen), ('S', 7, Some(false), false));
    let frozen = out.replace("==frozen\n0", "==frozen\n1");
    assert!(matches!(parse_poll(&frozen), Read::Thread(p) if p.frozen));
    // The thread's files are gone with the app: the app exited.
    assert_eq!(parse_poll("==stat\n==schedstat\n==wchan\n==frozen\n\n"), Read::Gone);
    // A half-written file or a torn read is skipped, not the app's exit.
    assert_eq!(parse_poll("==stat\n4321 (com.exa\n==schedstat\n1 2 3\n==wchan\n==frozen\n"), Read::Unreadable);
    assert_eq!(parse_poll(&format!("==stat\n{STAT}==schedstat\n\n==wchan\n==frozen\n")), Read::Unreadable);
    assert_eq!(parse_poll("nonsense"), Read::Unreadable);
    // No wait channel or cgroup file is a reading of an unknown wait, not frozen.
    let Read::Thread(hidden) = parse_poll(&format!("==stat\n{STAT}==schedstat\n1 2 3\n==wchan\n\n==frozen\n\n")) else { panic!() };
    assert_eq!((hidden.idle_wait, hidden.frozen), (None, false));
}

#[test]
fn a_frozen_app_is_idle_not_blocked() {
    let frozen = |state, run_ms| Poll { frozen: true, ..poll(state, run_ms, 10, Some(false)) };
    let mut d = Detector::new(500);
    for t in 0..10 {
        assert_eq!(d.observe(t * 500, frozen('D', 100)), None, "the freezer reports a frozen task as D");
    }
    // Thawed and still, it starts counting from the thaw, not from the freeze.
    assert_eq!(d.observe(5000, poll('D', 100, 10, None)), None);
    assert!(d.observe(5500, poll('D', 100, 10, None)).is_some());
}

#[test]
fn the_threshold_is_optional_and_under_the_system_anr() {
    assert_eq!(threshold(None, 5000), Ok(None));
    assert_eq!(threshold(Some(500), 5000), Ok(Some(500)));
    assert_eq!(threshold(Some(4999), 5000), Ok(Some(4999)));
    // Emulated CPUs: emu stretches the guest's timeouts, the input ANR's among them.
    assert_eq!((system_anr_ms(""), system_anr_ms("10\n"), system_anr_ms("0"), system_anr_ms("x")), (5000, 50_000, 5000, 5000));
    assert_eq!(threshold(Some(10_000), 50_000), Ok(Some(10_000)));
    assert!(threshold(Some(499), 5000).expect_err("low").contains("at least 500"));
    assert!(threshold(Some(-1), 5000).is_err());
    assert!(threshold(Some(5000), 5000).expect_err("system").contains("5 s ANR"));
}

#[test]
fn the_poll_interval_is_half_the_threshold_between_a_quarter_and_a_whole_second() {
    assert_eq!(interval(500), Duration::from_millis(250));
    assert_eq!(interval(1000), Duration::from_millis(500));
    assert_eq!(interval(4999), Duration::from_millis(1000));
    assert_eq!(interval(0), Duration::from_millis(250));
}

#[test]
fn a_main_thread_blocked_outside_epoll_is_a_stall_once_at_the_threshold() {
    let mut d = Detector::new(2000);
    assert_eq!(d.observe(0, poll('S', 100, 10, Some(false))), None, "the first reading has nothing to compare");
    assert_eq!(d.observe(500, poll('S', 100, 10, Some(false))), None);
    assert_eq!(d.observe(1500, poll('S', 100, 10, Some(false))), None);
    let h = d.observe(2000, poll('S', 100, 10, Some(false))).expect("stall");
    assert_eq!((h.since_ms, h.stalled_ms, h.kind), (0, 2000, Kind::Blocked));
    assert_eq!(d.observe(2500, poll('S', 100, 10, Some(false))), None, "one event per stall");
    // It runs again, then stalls again: a second event.
    assert_eq!(d.observe(3000, poll('S', 150, 12, Some(true))), None);
    assert_eq!(d.observe(3500, poll('D', 150, 12, None)), None);
    assert!(d.observe(5500, poll('D', 150, 12, None)).is_some_and(|h| h.kind == Kind::Blocked && h.since_ms == 3000));
}

#[test]
fn an_idle_looper_and_an_unreadable_wait_are_not_stalls() {
    let mut d = Detector::new(500);
    for t in 0..20 {
        assert_eq!(d.observe(t * 500, poll('S', 100, 10, Some(true))), None, "epoll is the looper waiting");
    }
    let mut d = Detector::new(500);
    for t in 0..20 {
        assert_eq!(d.observe(t * 500, poll('S', 100, 10, None)), None, "no wchan: the system's ANR decides");
    }
}

#[test]
fn a_thread_that_keeps_getting_a_timeslice_is_not_stalled_even_when_blocked_at_each_reading() {
    let mut d = Detector::new(1000);
    for t in 0..20u64 {
        assert_eq!(d.observe(t * 500, poll('S', 100 + t, 10 + t, Some(false))), None);
    }
}

#[test]
fn a_runnable_thread_that_never_runs_is_starved_and_a_spinning_one_is_busy() {
    let mut d = Detector::new(1000);
    d.observe(0, poll('R', 100, 5, None));
    d.observe(500, poll('R', 100, 5, None));
    assert_eq!(d.observe(1000, poll('R', 100, 5, None)).map(|h| h.kind), Some(Kind::Starved));

    let mut d = Detector::new(1000);
    assert_eq!(d.observe(0, poll('R', 0, 1, None)), None);
    assert_eq!(d.observe(500, poll('R', 480, 2, None)), None);
    assert_eq!(d.observe(1000, poll('R', 960, 3, None)).map(|h| h.kind), Some(Kind::Busy));
    // Half a core is no longer busy.
    let mut d = Detector::new(500);
    for t in 0..10u64 {
        assert_eq!(d.observe(t * 500, poll('R', t * 250, t, None)), None);
    }
    // A thread that runs at 10% of a core (a normal frame's work) is neither.
    let mut d = Detector::new(500);
    for t in 0..10u64 {
        assert_eq!(d.observe(t * 500, poll('R', t * 50, t, None)), None);
    }
}
