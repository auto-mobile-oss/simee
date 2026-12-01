use std::time::{Duration, Instant};

use serde_json::json;

use super::*;

fn opts(p: Value) -> Result<(Duration, usize, bool), String> {
    options(&p)
}

#[test]
fn the_options_default_to_a_minute_a_thousand_lines_and_no_stream() {
    assert_eq!(opts(json!({})), Ok((Duration::from_secs(60), 1_000, false)));
    assert_eq!(opts(json!({"last": "2h", "lines": 50, "stream": true})), Ok((Duration::from_secs(7_200), 50, true)));
}

#[test]
fn bad_options_are_refused_before_anything_runs() {
    for last in ["", "m", "0s", "10", "10x", "-5s", "1.5m"] {
        let e = opts(json!({"last": last})).expect_err(last);
        assert!(e.contains("<n>s"), "{last}: {e}");
    }
    assert!(opts(json!({"lines": 0})).expect_err("zero").contains("at least 1"));
    assert!(opts(json!({"predicate": "process == \"a\""})).expect_err("predicate").contains("iOS"));
    assert!(opts(json!({"stream": "yes"})).is_err(), "stream is a bool");
    // A null predicate is no predicate.
    assert!(opts(json!({"predicate": null})).is_ok());
}

#[test]
fn a_ring_keeps_the_newest_lines_of_a_window_and_drops_the_oldest_past_its_budget() {
    let t0 = Instant::now();
    let at = |s: u64| t0 + Duration::from_secs(s);
    let mut ring = Ring::new(100);
    for (i, line) in ["a", "b", "c", "d"].iter().enumerate() {
        ring.push(at(i as u64 * 10), (*line).to_owned());
    }
    let now = at(35);
    assert_eq!(ring.window(now, Duration::from_secs(60), 10), ["a", "b", "c", "d"]);
    assert_eq!(ring.window(now, Duration::from_secs(60), 2), ["c", "d"], "the newest n, oldest first");
    assert_eq!(ring.window(now, Duration::from_secs(20), 10), ["c", "d"], "the lines of the last 20 s");
    assert_eq!(ring.window(now, Duration::from_secs(1), 10), Vec::<String>::new());
    // Neighbour: a window longer than the host has been up still answers every line.
    assert_eq!(ring.window(now, Duration::from_secs(u64::MAX / 2), 10).len(), 4);

    let mut small = Ring::new(10);
    for i in 0..6 {
        small.push(at(i), format!("line{i}"));
    }
    assert_eq!(small.window(at(6), Duration::from_secs(60), 10), ["line5"], "7 bytes a line, a budget of 10");
}

#[cfg(unix)]
mod adb {
    use std::sync::Arc;

    use sim_android::testing::AdbRig;

    use super::*;

    fn alive(pid: u32) -> bool {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
        let start = Instant::now();
        while !f() {
            assert!(start.elapsed() < Duration::from_secs(5), "{what}");
            sleep(Duration::from_millis(5));
        }
    }

    /// A clock the test moves: nothing a stream's deadlines read passes unless the test says so.
    #[derive(Clone)]
    struct TestClock(Arc<(Instant, std::sync::Mutex<Duration>)>);

    impl TestClock {
        fn new() -> TestClock {
            TestClock(Arc::new((Instant::now(), Default::default())))
        }

        fn reader(&self) -> Clock {
            let me = self.clone();
            Arc::new(move || me.now())
        }

        fn now(&self) -> Instant {
            self.0.0 + *self.0.1.lock().expect("clock")
        }

        fn advance(&self, by: Duration) {
            *self.0.1.lock().expect("clock") += by;
        }
    }

    /// Waits until the stream's reader has put a line in its ring (its first line is an event, not
    /// a duration `answer` may run out of under load).
    fn first_line(tail: &SharedTail) {
        wait_for("the first line", || !lock(tail).ring.lines.is_empty());
    }

    const DAY: Duration = Duration::from_secs(86_400);
    const A: &str = "emulator-5554";
    const B: &str = "emulator-5556";

    fn read(streams: &mut Streams, rig: &AdbRig, serial: &str, boot: i32) -> Vec<String> {
        streams.lines(serial, boot, DAY, 100, &AdbSource(rig.adb(serial))).expect("lines")
    }

    #[test]
    fn two_devices_stream_their_own_logcat_at_once() {
        let rig = AdbRig::new("logs-two");
        rig.fake.logcat(A, &["11-29 10:00:00.000   1   1 I a-boot: first"]);
        rig.fake.logcat(B, &["11-29 10:00:00.000   2   2 I b-boot: first", "11-29 10:00:01.000   2   2 W b-boot: second"]);
        let mut streams = Streams::new(RING_BYTES, Duration::from_secs(60), Arc::new(Instant::now));

        assert_eq!(read(&mut streams, &rig, A, 1), ["11-29 10:00:00.000   1   1 I a-boot: first"], "the backlog, before any line is added");
        assert_eq!(read(&mut streams, &rig, B, 2).len(), 2);
        let (pa, pb) = (rig.fake.logcat_pid(A).expect("a's adb"), rig.fake.logcat_pid(B).expect("b's adb"));
        assert_ne!(pa, pb, "one adb logcat per device");

        // A line one device logs reaches its own stream and not the other's.
        rig.fake.logcat(A, &["11-29 10:00:02.000   1   1 E a-live: later"]);
        wait_for("a's new line", || read(&mut streams, &rig, A, 1).last().is_some_and(|l| l.contains("a-live")));
        let b = read(&mut streams, &rig, B, 2);
        assert!(b.iter().all(|l| l.contains("b-boot")), "{b:?}");
        rig.fake.logcat(B, &["11-29 10:00:03.000   2   2 E b-live: later"]);
        wait_for("b's new line", || read(&mut streams, &rig, B, 2).last().is_some_and(|l| l.contains("b-live")));
        let a = read(&mut streams, &rig, A, 1);
        assert!(a.iter().all(|l| l.contains("a-")), "{a:?}");

        // Each started once: reading again spawns nothing.
        let started = rig.fake.calls().iter().filter(|c| c.starts_with("logcat -v threadtime")).count();
        assert_eq!(started, 2, "{:?}", rig.fake.calls());
        assert_eq!((rig.fake.logcat_pid(A), rig.fake.logcat_pid(B)), (Some(pa), Some(pb)));
        streams.kept.values().for_each(|k| lock(&k.tail).end());
        wait_for("both adbs gone", || !alive(pa) && !alive(pb));
    }

    #[test]
    fn the_stream_asks_adb_for_info_and_up_with_a_backlog() {
        let rig = AdbRig::new("logs-args");
        rig.fake.logcat(A, &["11-29 10:00:00.000   1   1 I tag: line"]);
        let mut streams = Streams::new(RING_BYTES, Duration::from_secs(60), Arc::new(Instant::now));
        read(&mut streams, &rig, A, 1);
        assert!(rig.fake.calls().contains(&"logcat -v threadtime -T 500 *:I".to_owned()), "{:?}", rig.fake.calls());
        streams.kept.values().for_each(|k| lock(&k.tail).end());
    }

    #[test]
    fn a_stream_nobody_reads_stops_and_one_that_is_read_keeps_running() {
        let rig = AdbRig::new("logs-idle");
        let clock = TestClock::new();
        rig.fake.logcat(A, &["11-29 10:00:00.000   1   1 I tag: one"]);
        let mut streams = Streams::new(RING_BYTES, Duration::from_millis(300), clock.reader());
        let (tail, _) = streams.acquire(A, 1, &AdbSource(rig.adb(A))).expect("started");
        first_line(&tail);
        let pid = rig.fake.logcat_pid(A).expect("started");

        // Read more often than the idle period, for longer than it: still the same process.
        for _ in 0..12 {
            clock.advance(Duration::from_millis(50));
            assert_eq!(read(&mut streams, &rig, A, 1).len(), 1);
        }
        assert!(alive(pid), "a stream that is read keeps running");
        assert_eq!(rig.fake.logcat_pid(A), Some(pid));

        // Nobody reads for longer than the idle period: it stops by itself, its process gone.
        clock.advance(Duration::from_millis(400));
        wait_for("the idle stop", || !alive(pid));
        assert!(lock(&streams.kept[A].tail).ended);

        // The next read starts a fresh one, with the device's backlog.
        let (fresh, started) = streams.acquire(A, 1, &AdbSource(rig.adb(A))).expect("restarted");
        assert!(started, "a new stream");
        first_line(&fresh);
        assert_eq!(read(&mut streams, &rig, A, 1).len(), 1);
        let again = rig.fake.logcat_pid(A).expect("restarted");
        assert_ne!(again, pid);
        streams.kept.values().for_each(|k| lock(&k.tail).end());
    }

    #[test]
    fn a_device_that_boots_again_gets_a_new_stream_and_the_old_one_stops() {
        let rig = AdbRig::new("logs-boot");
        rig.fake.logcat(A, &["11-29 10:00:00.000   1   1 I tag: line"]);
        let mut streams = Streams::new(RING_BYTES, Duration::from_secs(60), Arc::new(Instant::now));
        read(&mut streams, &rig, A, 100);
        let first = rig.fake.logcat_pid(A).expect("first");
        read(&mut streams, &rig, A, 100);
        assert_eq!(rig.fake.logcat_pid(A), Some(first), "the same emulator process keeps its stream");
        read(&mut streams, &rig, A, 200);
        let second = rig.fake.logcat_pid(A).expect("second");
        assert_ne!(first, second);
        wait_for("the first boot's adb gone", || !alive(first));
        assert!(alive(second));
        streams.kept.values().for_each(|k| lock(&k.tail).end());
    }

    /// A source whose process is a `sleep` that prints nothing, with its pid recorded.
    struct Sleeper(std::sync::Mutex<Option<u32>>);

    impl Source for Sleeper {
        fn open(&self) -> Result<Pipe, String> {
            let mut child =
                std::process::Command::new("sleep").arg("30").stdout(std::process::Stdio::piped()).spawn().map_err(|e| e.to_string())?;
            *self.0.lock().expect("pid") = Some(child.id());
            let reader = child.stdout.take().ok_or("no output")?;
            let stop = move || {
                let _ = child.kill();
                let _ = child.wait();
            };
            Ok(Pipe { reader: Box::new(reader), stop: Box::new(stop) })
        }
    }

    #[test]
    fn a_stream_whose_thread_cant_start_leaves_no_process_behind() {
        for failing in ["simee-logcat", "simee-logcat-idle"] {
            let streams = Streams::new(RING_BYTES, Duration::from_secs(60), Arc::new(Instant::now));
            let spawn = |name: &str, job: Box<dyn FnOnce() + Send>| {
                if name == failing {
                    return Err(std::io::Error::other("no threads"));
                }
                std::thread::spawn(job);
                Ok(())
            };
            let source = Sleeper(Default::default());
            let e = streams.start_with(&source, &spawn).err().expect("refused");
            assert!(e.contains("no threads"), "{failing}: {e}");
            let pid = source.0.lock().expect("pid").expect("the process was started");
            // Killed and reaped (a zombie would still answer `kill -0`).
            wait_for("the process gone", || !alive(pid));
        }
    }

    #[test]
    fn a_silent_stream_is_answered_by_the_caller_on_every_call_and_kept() {
        let rig = AdbRig::new("logs-silent");
        let mut streams = Streams::new(RING_BYTES, Duration::from_secs(60), Arc::new(Instant::now));
        let source = AdbSource(rig.adb(A));
        // Two reads, as a window that polls makes: neither is an empty answer that blanks its view.
        for call in 1..=3 {
            let e = streams.lines(A, 1, DAY, 10, &source).expect_err("nothing printed yet");
            assert!(e.contains("nothing yet"), "call {call}: {e}");
        }
        let pid = rig.fake.logcat_pid(A).expect("started");
        assert!(alive(pid), "the stream stays for the next call");
        rig.fake.logcat(A, &["11-29 10:00:00.000   1   1 I tag: late"]);
        wait_for("the late line", || streams.lines(A, 1, DAY, 10, &source).is_ok_and(|l| l.len() == 1));
        assert_eq!(rig.fake.logcat_pid(A), Some(pid), "the same stream answered");
        streams.kept.values().for_each(|k| lock(&k.tail).end());
    }

    #[test]
    fn a_stream_that_stays_silent_is_stopped_and_not_started_again_at_once() {
        let rig = AdbRig::new("logs-silent-stop");
        let clock = TestClock::new();
        let mut streams = Streams::new(RING_BYTES, Duration::from_secs(60), clock.reader());
        streams.silent = Duration::from_millis(200);
        let source = AdbSource(rig.adb(A));
        let (tail, _) = streams.acquire(A, 1, &source).expect("started");
        wait_for("adb started", || rig.fake.logcat_pid(A).is_some());
        let pid = rig.fake.logcat_pid(A).expect("started");
        assert!(alive(pid));
        // Reading it doesn't keep it: the silence has a timeout of its own.
        let start = Instant::now();
        while alive(pid) {
            assert!(start.elapsed() < Duration::from_secs(5), "the silent adb logcat is stopped");
            clock.advance(Duration::from_millis(50));
            let _ = answer(&tail, false, A, DAY, 10, &clock.reader());
            sleep(Duration::from_millis(20));
        }
        let started = || rig.fake.calls().iter().filter(|c| c.starts_with("logcat ")).count();
        assert_eq!(started(), 1, "{:?}", rig.fake.calls());
        let e = streams.lines(A, 1, DAY, 10, &source).expect_err("backoff");
        assert!(e.contains("nothing for"), "{e}");
        assert_eq!(started(), 1, "a poll every two seconds doesn't start adb every two seconds");
        // Neighbour: a stream that printed something isn't a silent one, however long it runs.
        let other = AdbRig::new("logs-silent-neighbour");
        other.fake.logcat(A, &["11-29 10:00:00.000   1   1 I tag: one"]);
        let live_clock = TestClock::new();
        let mut live = Streams::new(RING_BYTES, Duration::from_secs(60), live_clock.reader());
        live.silent = Duration::from_millis(200);
        let source = AdbSource(other.adb(A));
        let (tail, _) = live.acquire(A, 1, &source).expect("started");
        first_line(&tail);
        assert_eq!(live.lines(A, 1, DAY, 10, &source).expect("lines").len(), 1);
        live_clock.advance(Duration::from_millis(600));
        sleep(Duration::from_millis(150));
        assert_eq!(live.lines(A, 1, DAY, 10, &source).expect("still running").len(), 1);
        live.kept.values().for_each(|k| lock(&k.tail).end());
    }

    #[test]
    fn a_stream_that_ends_at_once_is_an_error_not_an_empty_log() {
        // An adb that exits (a device it refuses): the caller answers from the AVD's files.
        let dir = std::path::PathBuf::from("/tmp").join(format!("sa-logs-exit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let adb = dir.join("adb");
        sim_android::testing::write_script(&adb, "echo 'adb: device offline' >&2\nexit 1\n");
        let source = AdbSource(sim_android::apps::Adb {
            adb,
            serial: A.into(),
            bundletool: None,
            pid_wait: Duration::ZERO,
            deadlines: sim_android::apps::Deadlines::default(),
        });
        let mut streams = Streams::new(RING_BYTES, Duration::from_secs(60), Arc::new(Instant::now));
        let e = streams.lines(A, 1, DAY, 10, &source).expect_err("ended");
        assert!(e.contains("ended"), "{e}");
        // Not retried at once, so a poll every two seconds doesn't spawn adb every two seconds.
        let again = streams.lines(A, 1, DAY, 10, &source).expect_err("backoff");
        assert!(again.contains("just after it started"), "{again}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
