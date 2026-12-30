use std::time::{Duration, Instant};

use serde_json::json;

use super::*;

fn opts(p: Value) -> Result<(Duration, usize, bool), String> {
    options(&p).map(|o| (o.last, o.lines, o.stream))
}

fn filters(p: Value) -> Result<Filters, String> {
    options(&p).map(|o| o.filters)
}

#[test]
fn a_clear_before_android_12_says_what_it_can_leave() {
    let q = |p: Value| query(&p).expect("query");
    let clear = q(json!({"clear": true, "buffer": "main"}));
    for api in [29, 30] {
        assert!(clear_warning(&clear, api).is_some_and(|w| w.contains("last 3 seconds") && w.contains("`since`")), "{api}");
    }
    assert_eq!(clear_warning(&clear, 31), None);
    assert_eq!(clear_warning(&q(json!({"buffer": "main"})), 30), None);
}

#[test]
fn no_filter_is_the_unfiltered_answer_and_each_filter_is_read() {
    let none = filters(json!({})).expect("none");
    assert_eq!(none, Filters { app: None, tags: vec![], min_level: 'I' });
    assert!(!none.any());
    // Info, said outright, keeps what the unfiltered answer keeps.
    assert!(!filters(json!({"min_level": "info"})).expect("info").any());
    let all = filters(json!({"bundle_id": "com.example.app", "tag": "MyApp", "min_level": "warn"})).expect("all");
    assert_eq!(all, Filters { app: Some("com.example.app".into()), tags: vec!["MyApp".into()], min_level: 'W' });
    assert_eq!(all.spec(), ["MyApp:W", "*:S"]);
    assert_eq!(filters(json!({"tag": "MyApp, OkHttp"})).expect("two").spec(), ["MyApp:I", "OkHttp:I", "*:S"]);
    assert_eq!(filters(json!({"min_level": "D"})).expect("letter").spec(), ["*:D"]);
    for (name, letter) in [("verbose", 'V'), ("Debug", 'D'), ("e", 'E'), ("FATAL", 'F'), ("assert", 'F'), ("warning", 'W')] {
        assert_eq!(filters(json!({"min_level": name})).expect(name).min_level, letter, "{name}");
    }
}

#[test]
fn a_filter_logcat_couldnt_read_is_refused() {
    for tag in ["", "a:b", "a b", "a,", "*"] {
        let e = filters(json!({"tag": tag})).expect_err(tag);
        assert!(e.starts_with("tag must be logcat tags"), "{tag}: {e}");
    }
    assert!(filters(json!({"min_level": "loud"})).expect_err("level").starts_with("min_level must be"));
    assert!(filters(json!({"bundle_id": "not a package; rm"})).is_err());
}

#[test]
fn an_apps_uid_is_its_own_line_of_pm_not_a_longer_names() {
    let out = "package:com.example.app.debug uid:10999\npackage:com.example.app uid:10123\n";
    assert_eq!(package_uid(out, "com.example.app"), Some(10123));
    assert_eq!(package_uid(out, "com.example.app.debug"), Some(10999));
    assert_eq!(package_uid(out, "com.example"), None);
    assert_eq!(package_uid("package:a.b uid:1000,10050\n", "a.b"), Some(1000), "a shared uid's first");
    assert_eq!(package_uid("", "a.b"), None);
}

const LOG: &[&str] = &[
    "--------- beginning of main",
    "11-29 10:00:00.000   100   100 D MyApp   : debug",
    "11-29 10:00:01.000   100   101 I MyApp   : info",
    "11-29 10:00:02.000   200   200 W Other   : warn",
    "11-29 10:00:03.000   100   100 E MyApp   : error",
    "11-29 10:00:04.000   300   300 E Other   : error",
];

#[test]
fn kept_lines_are_the_newest_of_the_tag_level_and_pids_asked_for() {
    let f = |p: Value| filters(p).expect("filters");
    let tail = |l: &[String]| l.iter().map(|l| l.rsplit(": ").next().unwrap_or("").to_owned()).collect::<Vec<_>>();
    let all = keep(LOG.iter().copied(), &f(json!({"min_level": "verbose"})), None, 100);
    assert_eq!(tail(&all), ["debug", "info", "warn", "error", "error"], "the banner isn't a log line");
    let mine = keep(LOG.iter().copied(), &f(json!({"tag": "MyApp"})), None, 100);
    assert_eq!(tail(&mine), ["info", "error"], "info and up by default");
    let pids = keep(LOG.iter().copied(), &f(json!({"min_level": "info"})), Some(&[100, 200]), 100);
    assert_eq!(tail(&pids), ["info", "warn", "error"]);
    let newest = keep(LOG.iter().copied(), &f(json!({"min_level": "verbose"})), None, 2);
    assert_eq!(newest, [LOG[4], LOG[5]], "the newest n, oldest first");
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
    // `stop_stream: true` is refused; false or null stops nothing and is fine.
    assert!(opts(json!({"stop_stream": true})).expect_err("stop_stream").contains("iOS"));
    assert!(opts(json!({"stop_stream": false})).is_ok());
    assert!(opts(json!({"stop_stream": null})).is_ok());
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
    // Neighbor: a window longer than the host has been up still answers every line.
    assert_eq!(ring.window(now, Duration::from_secs(u64::MAX / 2), 10).len(), 4);

    let mut small = Ring::new(10);
    for i in 0..6 {
        small.push(at(i), format!("line{i}"));
    }
    assert_eq!(small.window(at(6), Duration::from_secs(60), 10), ["line5"], "7 bytes a line, a budget of 10");
}

/// A fake adb whose `shell` runs the line on the host's `sh` with a fake guest's programs first
/// on its `PATH` (`getprop`, `pm`, `ps`, `date`, `logcat`, `dumpsys`), each logging its argv to
/// `guest.log`: the guest's side of a call runs as written. `logcat` prints `logcat.txt`, `dumpsys
/// dropbox --print <tag>` prints `dropbox.<tag>`, `getprop ro.build.version.sdk` prints `api`.
#[cfg(unix)]
pub(crate) struct GuestRig {
    root: sim_core::scratch::Scratch,
}

#[cfg(unix)]
impl GuestRig {
    pub(crate) fn new(tag: &str) -> GuestRig {
        let root = sim_core::scratch::Scratch::short(&format!("sa-guest-{tag}"));
        let guest = root.join("guest");
        std::fs::create_dir_all(&guest).expect("guest dir");
        let write = sim_android::testing::write_script;
        write(
            &root.join("adb"),
            "echo \"$*\" >> \"$(dirname \"$0\")/adb.log\"\n[ \"$1\" = -s ] && shift 2\n[ \"$1\" = shell ] || exit 1\nPATH=\"$(dirname \"$0\")/guest:$PATH\" exec /bin/sh -c \"$2\"\n",
        );
        let log = "d=$(dirname \"$0\"); echo \"$(basename \"$0\") $*\" >> \"$d/../guest.log\"\n";
        write(&guest.join("getprop"), &format!("{log}cat \"$d/../api\" 2>/dev/null || echo 36\n"));
        write(&guest.join("date"), &format!("{log}echo 1000000\n"));
        write(&guest.join("logcat"), &format!("{log}cat \"$d/../logcat.txt\" 2>/dev/null\n"));
        write(
            &guest.join("dumpsys"),
            &format!("{log}cat \"$d/../dropbox.$3\" 2>/dev/null || printf 'Drop box contents: 0 entries\\n\\n(No entries found.)\\n'\n"),
        );
        write(
            &guest.join("pm"),
            &format!(
                "{log}case \"$*\" in\n'list packages -U '*) printf 'package:com.example.app.debug uid:10999\\npackage:com.example.app uid:10123\\n';;\nlist\\ packages) printf 'package:com.example.app\\n';;\nesac\n"
            ),
        );
        write(
            &guest.join("ps"),
            &format!(
                "{log}printf '%s\\n' '  PID  PPID %CPU    RSS ELAPSED NAME                    CMDLINE' \
                 ' 4321   310  7.9 120332   00:42 com.example.app         com.example.app' \
                 ' 4400   310  7.9  60112   00:40 com.example.app:remote  com.example.app:remote' \
                 '  900   310  1.5 180224   14:40 com.android.systemui    com.android.systemui'\n"
            ),
        );
        GuestRig { root }
    }

    /// The directory the fake guest keeps its files in.
    pub(crate) fn root_dir(&self) -> &std::path::Path {
        self.root.path()
    }

    pub(crate) fn adb(&self, serial: &str) -> sim_android::apps::Adb {
        sim_android::apps::Adb {
            adb: self.root.join("adb"),
            serial: serial.into(),
            bundletool: None,
            pid_wait: Duration::ZERO,
            deadlines: sim_android::apps::Deadlines::default(),
            native: None,
        }
    }

    /// Sets what the fake guest reads from `name` (`api`, `logcat.txt`, `dropbox.<tag>`).
    pub(crate) fn guest_file(&self, name: &str, text: &str) {
        std::fs::write(self.root.join(name), text).expect("guest file");
    }

    /// Adds a program to the fake guest: `body` runs after the line that logs its argv, with `$d`
    /// the guest's directory.
    pub(crate) fn guest_program(&self, name: &str, body: &str) {
        let log = "d=$(dirname \"$0\"); echo \"$(basename \"$0\") $*\" >> \"$d/../guest.log\"\n";
        sim_android::testing::write_script(&self.root.join("guest").join(name), &format!("{log}{body}"));
    }

    /// Each guest program run, `<name> <args>`, in order.
    pub(crate) fn guest_calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.root.join("guest.log")).unwrap_or_default().lines().map(str::to_owned).collect()
    }

    /// Each adb invocation's arguments, in order.
    pub(crate) fn adb_calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.root.join("adb.log")).unwrap_or_default().lines().map(str::to_owned).collect()
    }
}

#[cfg(unix)]
mod one_shot {
    use super::*;

    const SERIAL: &str = "emulator-5554";

    fn rig(tag: &str, api: u32) -> GuestRig {
        let rig = GuestRig::new(tag);
        rig.guest_file("api", &format!("{api}\n"));
        rig.guest_file("logcat.txt", &format!("{}\n", LOG.join("\n")));
        rig
    }

    fn logcat_call(rig: &GuestRig) -> String {
        rig.guest_calls().into_iter().find(|c| c.starts_with("logcat ")).expect("logcat ran")
    }

    #[test]
    fn an_app_on_api_30_and_up_is_filtered_by_its_uid_in_the_guest() {
        let rig = rig("uid", 34);
        let f = filters(json!({"bundle_id": "com.example.app", "tag": "MyApp", "min_level": "debug"})).expect("filters");
        let lines = device_lines(&rig.adb(SERIAL), &f, None, Duration::from_secs(120), 100).expect("lines");
        // The window by the guest's clock (`date` says 1000000), the uid, then the spec.
        assert_eq!(logcat_call(&rig), "logcat -d -v threadtime -t 999880.000 --uid=10123 MyApp:D *:S");
        assert!(rig.guest_calls().iter().any(|c| c == "pm list packages -U com.example.app"), "{:?}", rig.guest_calls());
        // The fake guest's logcat ignores its arguments; the tag and level are kept here too.
        assert_eq!(lines, [LOG[1], LOG[2], LOG[4]]);
    }

    #[test]
    fn an_app_before_api_30_is_filtered_by_its_processes_pids() {
        let rig = rig("pids", 29);
        rig.guest_file(
            "logcat.txt",
            "11-29 10:00:00.000  4321  4321 I App     : main\n11-29 10:00:01.000  4400  4400 I App     : remote\n11-29 10:00:02.000   900   900 I Ui      : other\n",
        );
        let f = filters(json!({"bundle_id": "com.example.app"})).expect("filters");
        let lines = device_lines(&rig.adb(SERIAL), &f, None, Duration::from_secs(60), 100).expect("lines");
        assert_eq!(lines.len(), 2, "both of the app's processes, not SystemUI's: {lines:?}");
        assert_eq!(logcat_call(&rig), "logcat -d -v threadtime -t 999940.000 *:I");
        // An app with no process has nothing that can be told apart: no logcat at all, and an
        // error that says why, not an empty list that reads as "no lines" (it just crashed).
        let none = filters(json!({"bundle_id": "com.example.gone"})).expect("filters");
        let before = rig.guest_calls().len();
        let e = device_lines(&rig.adb(SERIAL), &none, None, Duration::from_secs(60), 100).expect_err("no process");
        assert!(e.starts_with("com.example.gone has no running process: before API 30"), "{e}");
        assert!(e.contains("API 30 and up"), "{e}");
        assert!(!rig.guest_calls()[before..].iter().any(|c| c.starts_with("logcat ")), "{:?}", rig.guest_calls());
    }

    #[test]
    fn a_tag_and_level_alone_ask_nothing_about_apps_and_an_uninstalled_app_is_an_error() {
        let rig = rig("tag", 36);
        let f = filters(json!({"tag": "Other", "min_level": "error"})).expect("filters");
        let lines = device_lines(&rig.adb(SERIAL), &f, None, Duration::from_secs(86_400 * 30), 100).expect("lines");
        assert_eq!(lines, [LOG[5]]);
        assert_eq!(logcat_call(&rig), "logcat -d -v threadtime -t 0.000 Other:E *:S", "a window before the guest's epoch starts at 0");
        assert!(!rig.guest_calls().iter().any(|c| c.starts_with("pm ") || c.starts_with("getprop ")), "{:?}", rig.guest_calls());
        let f = filters(json!({"bundle_id": "com.example.missing"})).expect("filters");
        assert_eq!(
            device_lines(&rig.adb(SERIAL), &f, None, Duration::from_secs(60), 100),
            Err("com.example.missing isn't installed on the device".into())
        );
    }

    #[test]
    fn a_logcat_cut_at_its_cap_is_an_error_not_its_oldest_lines() {
        let rig = rig("cut", 36);
        // One line past the cap: what was read is the oldest 16 MiB, the newest lines lost.
        let line = "11-29 10:00:00.000   100   100 I MyApp   : xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n";
        rig.guest_file("logcat.txt", &line.repeat(ONE_SHOT.max_bytes / line.len() + 2));
        let f = filters(json!({"tag": "MyApp"})).expect("filters");
        let e = device_lines(&rig.adb(SERIAL), &f, None, Duration::from_secs(60), 100).expect_err("cut");
        assert!(e.starts_with("logcat printed more than 16 MiB for this window"), "{e}");
        // Neighbor: just under the cap is answered.
        rig.guest_file("logcat.txt", &line.repeat(ONE_SHOT.max_bytes / line.len() - 1));
        assert_eq!(device_lines(&rig.adb(SERIAL), &f, None, Duration::from_secs(60), 3).map(|l| l.len()), Ok(3));
    }
}

/// The logcat file emu wrote under a fresh AVD directory, and that directory.
#[cfg(unix)]
fn saved_logcat(tag: &str) -> sim_core::scratch::Scratch {
    let dir = sim_core::scratch::Scratch::new(&format!("sa-logfile-{tag}"));
    let state = emu_avd::state_dir(&dir);
    std::fs::create_dir_all(&state).expect("state dir");
    // As emu writes it: info and up only.
    std::fs::write(state.join("logcat.txt"), format!("{}\n", LOG[2..].join("\n"))).expect("logcat");
    dir
}

/// The regex is applied before the `lines` cap: the newest matches, not the matches among the newest.
#[cfg(unix)]
#[test]
fn a_regex_keeps_the_newest_matches_not_the_matches_among_the_newest() {
    let dir = saved_logcat("regex-cap");
    let f = filters(json!({"tag": "Other"})).expect("filters");
    let re = log_query::parse_regex(&json!({"regex": "warn"})).expect("regex");
    // One line matches and it is older than the newest line: a cap before the regex would lose it.
    assert_eq!(file_lines(Some(&dir), &f, re.as_ref(), 1, "off"), Ok(vec![LOG[3].to_owned()]));
    assert_eq!(file_lines(Some(&dir), &f, None, 1, "off"), Ok(vec![LOG[5].to_owned()]));
}

#[cfg(unix)]
#[test]
fn the_saved_logcat_answers_a_tag_and_level_and_refuses_what_it_cant_hold() {
    let dir = saved_logcat("refuse");
    let f = |p: Value| filters(p).expect("filters");
    let why = "phone isn't running";
    let got = file_lines(Some(&dir), &f(json!({"tag": "Other"})), None, 100, why).expect("tag");
    assert_eq!(got, [LOG[3], LOG[5]]);
    assert_eq!(file_lines(Some(&dir), &f(json!({"min_level": "error"})), None, 100, why), Ok(vec![LOG[4].to_owned(), LOG[5].to_owned()]));
    // Below info: the file never had those lines, so an empty answer would be a false "none".
    for level in ["debug", "verbose"] {
        let e = file_lines(Some(&dir), &f(json!({"min_level": level})), None, 100, why).expect_err(level);
        assert!(e.starts_with("phone isn't running: emu's saved logcat holds info and up only (`*:I`)"), "{level}: {e}");
    }
    let e = file_lines(Some(&dir), &f(json!({"bundle_id": "com.example.app"})), None, 100, "adb can't reach phone (adb not found)")
        .expect_err("app");
    assert_eq!(e, "adb can't reach phone (adb not found): an app's lines (com.example.app) are read from the running device over adb");
    assert_eq!(file_lines(None, &f(json!({"tag": "Other"})), None, 100, why), Ok(Vec::new()), "no AVD directory, no file");
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn levels_order_verbose_to_fatal() {
    assert!(below('V', 'I') && below('D', 'I'));
    assert!(!below('I', 'I') && !below('W', 'I') && !below('F', 'E'));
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
        // A new stream's first call waits only `FIRST_LINE` for the fake adb to print: a loaded host
        // (coverage) can take longer, and the stream stays up to answer a later call.
        let start = Instant::now();
        loop {
            match streams.lines(serial, boot, DAY, 100, &AdbSource(rig.adb(serial))) {
                Ok(lines) => return lines,
                Err(e) => {
                    assert!(e.contains("printed nothing yet") && start.elapsed() < Duration::from_secs(30), "lines: {e:?}");
                    sleep(Duration::from_millis(10));
                }
            }
        }
    }

    #[test]
    fn two_devices_stream_their_own_logcat_at_once() {
        let rig = AdbRig::new("logs-two");
        rig.fake.logcat(A, &["11-29 10:00:00.000   1   1 I a-boot: first"]);
        rig.fake.logcat(B, &["11-29 10:00:00.000   2   2 I b-boot: first", "11-29 10:00:01.000   2   2 W b-boot: second"]);
        let mut streams = Streams::new(RING_BYTES, Duration::from_secs(60), Arc::new(Instant::now));

        assert_eq!(read(&mut streams, &rig, A, 1), ["11-29 10:00:00.000   1   1 I a-boot: first"], "the backlog, before any line is added");
        // The first call returns at the first line the reader has put in the ring; the second can
        // still be on its way on a loaded host.
        wait_for("b's two backlog lines", || read(&mut streams, &rig, B, 2).len() == 2);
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
        streams.first_line = Duration::from_millis(50);
        let source = AdbSource(rig.adb(A));
        // Two reads, as a window that polls makes: neither is an empty answer that blanks its view.
        for call in 1..=3 {
            let e = streams.lines(A, 1, DAY, 10, &source).expect_err("nothing printed yet");
            assert!(e.contains("nothing yet"), "call {call}: {e}");
        }
        wait_for("adb started", || rig.fake.logcat_pid(A).is_some());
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
            let _ = answer(&tail, false, FIRST_LINE, A, DAY, 10, &clock.reader());
            sleep(Duration::from_millis(20));
        }
        let started = || rig.fake.calls().iter().filter(|c| c.starts_with("logcat ")).count();
        assert_eq!(started(), 1, "{:?}", rig.fake.calls());
        let e = streams.lines(A, 1, DAY, 10, &source).expect_err("backoff");
        assert!(e.contains("nothing for"), "{e}");
        assert_eq!(started(), 1, "a poll every two seconds doesn't start adb every two seconds");
        // Neighbor: a stream that printed something isn't a silent one, however long it runs.
        let other = AdbRig::new("logs-silent-neighbor");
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
        let dir = sim_core::scratch::Scratch::short("sa-logs-exit");
        std::fs::create_dir_all(&dir).expect("dir");
        let adb = dir.join("adb");
        sim_android::testing::write_script(&adb, "echo 'adb: device offline' >&2\nexit 1\n");
        let source = AdbSource(sim_android::apps::Adb {
            adb,
            serial: A.into(),
            bundletool: None,
            pid_wait: Duration::ZERO,
            deadlines: sim_android::apps::Deadlines::default(),
            native: None,
        });
        let mut streams = Streams::new(RING_BYTES, Duration::from_secs(60), Arc::new(Instant::now));
        let e = streams.lines(A, 1, DAY, 10, &source).expect_err("ended");
        assert!(e.contains("ended"), "{e}");
        // Not retried at once, so a poll every two seconds doesn't spawn adb every two seconds.
        let again = streams.lines(A, 1, DAY, 10, &source).expect_err("backoff");
        assert!(again.contains("just after it started"), "{again}");
    }
}

/// What a routed read (#2477) asks for, and what it refuses.
#[test]
fn backend_buffer_since_and_clear_route_a_read() {
    assert_eq!(routed(&json!({})), Ok(false));
    assert_eq!(routed(&json!({"clear": false, "buffer": null, "regex": "x"})), Ok(false), "regex alone filters the old answer");
    for p in [json!({"backend": "auto"}), json!({"buffer": "crash"}), json!({"since": 1}), json!({"clear": true})] {
        assert_eq!(routed(&p), Ok(true), "{p}");
    }
    let q = query(&json!({"buffer": "events,crash", "since": 1_000, "lines": 5})).expect("query");
    assert_eq!((q.buffers, q.since_ms, q.clear, q.lines), (vec![Buffer::Events, Buffer::Crash], Some(1_000), false, 5));
    assert_eq!(query(&json!({})).expect("default").buffers, Buffer::DEFAULT, "logcat's own default buffers");
    assert!(query(&json!({"clear": true, "tag": "x"})).expect_err("clear+tag").starts_with("clear empties whole buffers"));
    assert!(query(&json!({"clear": true, "regex": "x"})).is_err());
    assert!(query(&json!({"since": 5, "stream": true})).expect_err("stream").contains("kept stream"));
    assert!(query(&json!({"buffer": "kernel"})).is_err());
}

/// A guest agent that answers each request with `reply` and records it.
struct FakeAgent {
    reply: Value,
    asked: std::cell::RefCell<Vec<Value>>,
}

impl crate::android_ime::Agent for FakeAgent {
    fn request(&self, req: &Value) -> Result<Value, String> {
        self.asked.borrow_mut().push(req.clone());
        Ok(self.reply.clone())
    }
}

/// A guest whose `logcat` prints `out` and records each command.
struct FakeShell {
    out: String,
    api: u32,
    ran: std::cell::RefCell<Vec<String>>,
}

impl Shell for FakeShell {
    fn run(&self, program: &str, args: &[String]) -> Result<String, String> {
        self.ran.borrow_mut().push(format!("{program} {}", args.join(" ")));
        Ok(if args.first().is_some_and(|a| a == "-c") && program == "logcat" { String::new() } else { self.out.clone() })
    }
    fn api_level(&self) -> Result<u32, String> {
        Ok(self.api)
    }
    fn app_uid(&self, _: &str) -> Result<u32, String> {
        Ok(10_050)
    }
    fn app_pids(&self, _: &str) -> Result<Vec<i32>, String> {
        Ok(vec![10])
    }
    fn uid_name(&self, uid: u32) -> Option<String> {
        self.ran.borrow_mut().push(format!("id -un {uid}"));
        (uid == 2000).then(|| "shell".to_owned())
    }
}

/// The same log read both ways: the agent's entries and stock logcat's lines of them give one
/// result, filtered by tag, level and regex alike.
#[test]
fn the_native_and_stock_paths_give_one_result() {
    let agent = FakeAgent {
        reply: json!({"ok": true, "uid": 10_050, "entries": [
            [1_765_270_800, 1_000_000, 0, 10, 11, 10_050, "D", "App", "starting"],
            [1_765_270_801, 2_000_000, 0, 10, 11, 10_050, "E", "App", "FATAL EXCEPTION: main\njava.lang.RuntimeException: boom"],
            [1_765_270_802, 0, 0, 20, 20, 1_000, "E", "Other", "FATAL but not ours"],
        ]}),
        asked: Default::default(),
    };
    let shell = FakeShell {
        out: [
            "--------- beginning of crash",
            "12-09 09:00:00.001    10    11 D App     : starting",
            "12-09 09:00:01.002    10    11 E App     : FATAL EXCEPTION: main",
            "12-09 09:00:01.002    10    11 E App     : java.lang.RuntimeException: boom",
        ]
        .join("\n"),
        api: 36,
        ran: Default::default(),
    };
    let p = json!({"bundle_id": "com.example.app", "buffer": "crash", "since": 1_765_270_799_000_i64, "regex": "FATAL|Runtime"});
    let q = query(&p).expect("query");
    let re = log_query::parse_regex(&p).expect("regex");
    let native = run_native(&agent, &q, re.as_ref()).expect("native");
    let stock = run_stock(&shell, &q, re.as_ref()).expect("stock");
    assert_eq!(native, stock);
    assert_eq!(native["lines"].as_array().map(Vec::len), Some(2), "{native}");
    assert_eq!(native["buffers"], json!(["crash"]));
    assert_eq!(
        agent.asked.borrow()[0],
        json!({"op": "logs", "lids": [4], "start_ms": 1_765_270_799_000_i64, "last_ms": null, "package": "com.example.app", "clear": false})
    );
    let ran = shell.ran.borrow()[0].clone();
    assert!(ran.ends_with("sh 1765270799.000 -b crash --uid=10050 *:I"), "{ran}");
}

#[test]
fn clear_empties_the_buffers_on_both_paths() {
    let agent = FakeAgent { reply: json!({"ok": true, "cleared": [0, 2]}), asked: Default::default() };
    let shell = FakeShell { out: String::new(), api: 36, ran: Default::default() };
    let q = query(&json!({"clear": true, "buffer": "main,events"})).expect("query");
    let native = run_native(&agent, &q, None).expect("native");
    assert_eq!(native, run_stock(&shell, &q, None).expect("stock"));
    assert_eq!(native, json!({"lines": [], "buffers": ["main", "events"], "cleared": true}));
    assert_eq!(agent.asked.borrow()[0]["clear"], true);
    assert_eq!(*shell.ran.borrow(), ["logcat -c -b main -b events"]);
}

/// Without `since` the stock read starts `last` back by the guest's clock, and before API 30 an
/// app's lines are told by its pids.
#[test]
fn the_stock_window_and_an_old_apps_pids() {
    let shell = FakeShell {
        out: "12-09 09:00:00.001    10    11 I App     : mine\n12-09 09:00:00.002    99    99 I App     : not\n".into(),
        api: 29,
        ran: Default::default(),
    };
    let q = query(&json!({"bundle_id": "com.example.app", "backend": "stock", "last": "2m"})).expect("query");
    let got = run_stock(&shell, &q, None).expect("stock");
    assert_eq!(got["lines"], json!(["12-09 09:00:00.001    10    11 I App     : mine"]));
    let ran = shell.ran.borrow()[0].clone();
    assert!(ran.contains(" sh 120 -b main -b system -b crash *:I"), "{ran}");
}

/// The command a stock read of an app's lines builds, per API level: `--uid` from API 31, whose
/// logcat has it; API 30's answers `Unknown option '--uid=..'`, so there `-v uid` labels each line
/// and the uid column is filtered here; before, nothing (the app's pids are filtered here).
#[test]
fn an_apps_logcat_arguments_follow_the_api_level() {
    assert_eq!(app_logcat_args(36, 10_050), ["--uid=10050"]);
    assert_eq!(app_logcat_args(31, 10_050), ["--uid=10050"]);
    assert_eq!(app_logcat_args(30, 10_050), ["-v", "uid"]);
    assert!(app_logcat_args(29, 10_050).is_empty());
    for (api, tail) in [(31, "-b main --uid=10050 *:I"), (30, "-b main -v uid *:I")] {
        let shell = FakeShell { out: String::new(), api, ran: Default::default() };
        let q = query(&json!({"bundle_id": "com.example.app", "buffer": "main", "since": 1_765_270_799_000_i64})).expect("query");
        run_stock(&shell, &q, None).expect("stock");
        let ran = shell.ran.borrow().last().cloned().expect("ran");
        assert!(ran.ends_with(tail), "API {api}: {ran}");
        // An app's own uid is printed as a number: no name is asked for.
        assert!(!shell.ran.borrow().iter().any(|c| c.starts_with("id ")), "API {api}: {:?}", shell.ran.borrow());
    }
}

/// `-v uid`'s column (a number, or a name of at most five characters) right after the time, the
/// colon kept (the other formats' form).
#[test]
fn a_uid_column_line_is_the_apps_threadtime_line_or_none() {
    let line = "12-09 09:00:00.001 10050:   10    11 I App     : mine";
    assert_eq!(uid_column_line(line, 10_050, None).as_deref(), Some("12-09 09:00:00.001    10    11 I App     : mine"));
    assert_eq!(uid_column_line(line, 10_051, None), None, "another app's");
    // A five-digit pid right after the colon, and a name in place of the number.
    let named = "12-09 09:00:00.001 shell:12345 12345 W Tag     : a: b";
    assert_eq!(uid_column_line(named, 2000, Some("shell")).as_deref(), Some("12-09 09:00:00.001 12345 12345 W Tag     : a: b"));
    assert_eq!(uid_column_line(named, 2000, None).as_deref(), Some("12-09 09:00:00.001 12345 12345 W Tag     : a: b"), "bionic's name");
    assert_eq!(uid_column_line(named, 1000, None), None, "another uid's name");
    assert_eq!(uid_column_line(" root:    1     1 I init    : x", 0, Some("root")), None, "no time");
    assert_eq!(uid_column_line("--------- beginning of main", 0, None), None);
    assert_eq!(uid_column_line("12-09 09:00:00.001          10    11 I App     : no uid", 10_050, None), None);
}

/// API 30 reads an app's lines (#2957's device check: `--uid` is unknown there) by the uid column,
/// printed as the threadtime lines the native path gives, and shell's by its name.
#[test]
fn api_30_keeps_an_apps_lines_by_the_uid_column() {
    let agent = FakeAgent {
        reply: json!({"ok": true, "uid": 10_050, "entries": [
            [1_765_270_800, 1_000_000, 0, 10, 11, 10_050, "I", "App", "mine"],
            [1_765_270_800, 2_000_000, 0, 20, 20, 1_000, "I", "App", "not"],
        ]}),
        asked: Default::default(),
    };
    let shell = FakeShell {
        out: [
            "--------- beginning of main",
            "12-09 09:00:00.001 10050:   10    11 I App     : mine",
            "12-09 09:00:00.002  1000:   20    20 I App     : not",
        ]
        .join("\n"),
        api: 30,
        ran: Default::default(),
    };
    let q = query(&json!({"bundle_id": "com.example.app", "buffer": "main", "since": 1_765_270_799_000_i64})).expect("query");
    let stock = run_stock(&shell, &q, None).expect("stock");
    assert_eq!(stock, run_native(&agent, &q, None).expect("native"));
    assert_eq!(stock["lines"], json!(["12-09 09:00:00.001    10    11 I App     : mine"]));
    let mut shell = shell;
    shell.out = "12-09 09:00:00.001 shell: 4321  4321 I Sh      : from shell\n12-09 09:00:00.002  root:    1     1 I init    : x\n".into();
    struct ShellUid(FakeShell);
    impl Shell for ShellUid {
        fn run(&self, program: &str, args: &[String]) -> Result<String, String> {
            self.0.run(program, args)
        }
        fn api_level(&self) -> Result<u32, String> {
            self.0.api_level()
        }
        fn app_uid(&self, _: &str) -> Result<u32, String> {
            Ok(2000)
        }
        fn app_pids(&self, p: &str) -> Result<Vec<i32>, String> {
            self.0.app_pids(p)
        }
        fn uid_name(&self, uid: u32) -> Option<String> {
            self.0.uid_name(uid)
        }
    }
    let sh = ShellUid(shell);
    let q = query(&json!({"bundle_id": "com.android.shell", "buffer": "main", "since": 1_765_270_799_000_i64})).expect("query");
    let got = run_stock(&sh, &q, None).expect("stock");
    assert_eq!(got["lines"], json!(["12-09 09:00:00.001  4321  4321 I Sh      : from shell"]));
    assert!(sh.0.ran.borrow().iter().any(|c| c == "id -un 2000"), "{:?}", sh.0.ran.borrow());
}

/// API 30's `logcat -v threadtime -v uid` lines (AOSP 11 logprint.cpp, `FORMAT_THREADTIME`): the
/// uid as `%5s:` or `%5d:` after the time, its colon turned into a space, then `%5d %5d` pid and
/// tid. #2971: uid 2000's lines print `shell` and none were kept.
#[test]
fn api_30_threadtime_uid_columns_match_by_number_or_name() {
    let tt = |pid: &str| format!("12-10 01:23:45.678 {pid}  4321 W SimeeE2e: msg");
    // uid 2000 as bionic names it, with no name from the guest (toybox `id -un 2000` has none).
    let shell = "12-10 01:23:45.678 shell  4321  4321 W SimeeE2e: msg";
    assert_eq!(uid_column_line(shell, 2000, None), Some(tt(" 4321")));
    assert_eq!(uid_column_line(shell, 2000, Some("shell")), Some(tt(" 4321")));
    assert_eq!(uid_column_line(shell, 10_050, None), None, "an app's uid");
    // A five-digit pid leaves one space; a short name is padded to five.
    let wide = "12-10 01:23:45.678 shell 12345 12345 W SimeeE2e: msg";
    assert_eq!(uid_column_line(wide, 2000, None).as_deref(), Some("12-10 01:23:45.678 12345 12345 W SimeeE2e: msg"));
    let root = "12-10 01:23:45.678  root     1     1 I init    : x";
    assert_eq!(uid_column_line(root, 0, None).as_deref(), Some("12-10 01:23:45.678     1     1 I init    : x"));
    // A name longer than five (`system`, `u0_a123`) is printed as its number.
    let system = "12-10 01:23:45.678  1000   612   640 I ActivityManager: Start proc";
    assert_eq!(uid_column_line(system, 1000, None).as_deref(), Some("12-10 01:23:45.678   612   640 I ActivityManager: Start proc"));
    assert_eq!(uid_column_line(system, 2000, None), None);
    let app = "12-10 01:23:45.678 10123  4321  4322 D App     : mine";
    assert_eq!(uid_column_line(app, 10_123, None).as_deref(), Some("12-10 01:23:45.678  4321  4322 D App     : mine"));
    assert_eq!(uid_column_line(app, 10_124, None), None);
    // Another user's app: seven digits run into the pid's padding.
    let other_user = "12-10 01:23:45.678 1010123  4321  4322 D App     : theirs";
    assert_eq!(uid_column_line(other_user, 1_010_123, None).as_deref(), Some("12-10 01:23:45.678  4321  4322 D App     : theirs"));
    // A name, whichever printed: an app's `u0_a123`, a short one (`u0_a5`), wider padding.
    let named_app = "12-10 01:23:45.678 u0_a123  4321  4322 D App     : mine";
    assert!(uid_column_line(named_app, 10_123, None).is_some());
    assert!(uid_column_line("12-10 01:23:45.678 u0_a5  4321  4322 D App     : x", 10_005, None).is_some());
    assert!(uid_column_line("12-10 01:23:45.678  shell  4321  4321 W SimeeE2e: msg", 2000, None).is_some());
    assert_eq!(uid_column_line("12-10 01:23:45.678  shell  4321  4321 W SimeeE2e: msg", 2000, None), Some(tt(" 4321")));
    // No uid (logd's `uid < 0`: six spaces), a plain threadtime line, a banner.
    assert_eq!(uid_column_line("12-10 01:23:45.678        4321  4321 W SimeeE2e: msg", 4321, None), None);
    assert_eq!(uid_column_line("12-10 01:23:45.678  4321  4321 W SimeeE2e: msg", 4321, None), None);
    assert_eq!(uid_column_line("--------- beginning of main", 2000, None), None);
}

/// Bionic's `getpwuid` names, which logcat prints when five characters or fewer.
#[test]
fn android_uid_names_follow_bionic() {
    assert_eq!(android_uid_name(0).as_deref(), Some("root"));
    assert_eq!(android_uid_name(2000).as_deref(), Some("shell"));
    assert_eq!(android_uid_name(1000), None, "`system` is longer than logcat prints");
    assert_eq!(android_uid_name(10_123).as_deref(), Some("u0_a123"));
    assert_eq!(android_uid_name(1_010_123).as_deref(), Some("u10_a123"));
    assert_eq!(android_uid_name(99_005).as_deref(), Some("u0_i5"));
    assert_eq!(android_uid_name(102_000).as_deref(), Some("u1_shell"));
}

/// #2971's device read: API 30 `-v uid` lines of `com.android.shell`, with no name from the guest,
/// kept as the threadtime lines the native path returns.
#[test]
fn api_30_keeps_shells_lines_without_the_guests_name() {
    struct Api30Shell(String);
    impl Shell for Api30Shell {
        fn run(&self, _: &str, _: &[String]) -> Result<String, String> {
            Ok(self.0.clone())
        }
        fn api_level(&self) -> Result<u32, String> {
            Ok(30)
        }
        fn app_uid(&self, _: &str) -> Result<u32, String> {
            Ok(2000)
        }
        fn app_pids(&self, _: &str) -> Result<Vec<i32>, String> {
            Ok(Vec::new())
        }
        fn uid_name(&self, _: u32) -> Option<String> {
            None
        }
    }
    let sh = Api30Shell(
        [
            "--------- beginning of main",
            "12-10 01:23:45.678 shell  4321  4321 W SimeeE2e: marker one",
            "12-10 01:23:45.679  1000   612   640 I ActivityManager: not shell's",
            "12-10 01:23:45.680 shell  4321  4321 W SimeeE2e: marker two",
        ]
        .join("\n"),
    );
    let q = query(&json!({"bundle_id": "com.android.shell", "buffer": "main", "since": 1_765_270_799_000_i64})).expect("query");
    let got = run_stock(&sh, &q, None).expect("stock");
    assert_eq!(
        got["lines"],
        json!(["12-10 01:23:45.678  4321  4321 W SimeeE2e: marker one", "12-10 01:23:45.680  4321  4321 W SimeeE2e: marker two"])
    );
}
