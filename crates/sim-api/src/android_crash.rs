//! `crash_reports` on Android: the crashes the device's DropBoxManager kept (an app's Java crash,
//! ANR and native crash, a system app's, an old image's native tombstone), read with one guest
//! shell loop of `dumpsys dropbox --print` ([`sim_core::dropbox`]) and answered in iOS's shape: a
//! list of strings, newest first, each a report whose first line says when, what and where. Under it
//! come the `Stand-in:` headers of what the app had used by then that the device only stands in for
//! ([`crate::android_stand_ins`], #5473). With `wait_ms`, once DropBox has the crashes of the device's
//! crash log ([`sim_core::crash_drain`], #4283).

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_android::Android;
use sim_core::app_state::{Clock, HostClock, Poll};
use sim_core::crash_drain;
use sim_core::failure_feed::{GUEST_COMMAND, Guest};
use sim_core::stand_ins::StandIn;

use crate::params::str_param;

/// How long the dump may run, and how much of it is read (an ANR's entry holds every thread's
/// stack, so a few can be megabytes).
const DUMP: sim_android::procs::ExecLimits = sim_android::procs::ExecLimits { timeout: Duration::from_secs(30), max_bytes: 16 << 20 };

/// `crash_reports` for the running device `d`: every crash report, or `bundle_id`'s app's.
pub(crate) fn crash_reports(android: &Android, d: &sim_android::Device, p: &Value) -> Result<Value, String> {
    let (app, details, wait) = request(p)?;
    // Best effort: a log that can't be read leaves the reports as they are, and `stand_ins` says why.
    let stand_ins = || crate::android_stand_ins::read(android, d, &json!({})).map(|(found, _)| found).unwrap_or_default();
    let adb = d.adb(android)?;
    match wait {
        None => reports(&adb, app, details, DUMP, stand_ins),
        Some(limit) => drained(&mut HostClock, limit, &adb, app, details, stand_ins),
    }
}

/// What `crash_reports` refuses by its parameters alone ([`crate::android::EARLY`]).
pub(crate) fn crash_reports_request(p: &Value) -> Result<(), String> {
    request(p).map(drop)
}

/// `crash_reports`' app, `details` and wait.
pub(crate) fn request(p: &Value) -> Result<(Option<&str>, bool, Option<Duration>), String> {
    Ok((watched_app(p)?, crate::params::opt_bool(p, "details")?.unwrap_or(false), crash_drain::wait_ms(p)?))
}

/// `crash_reports {wait_ms}`: the reports once they name every process the device's crash log says
/// crashed lately (`app`'s processes when given), or `limit` has passed. With `details` the entries
/// are beside them.
fn drained(
    clock: &mut impl Clock,
    limit: Duration,
    adb: &sim_android::apps::Adb,
    app: Option<&str>,
    details: bool,
    stand_ins: impl FnOnce() -> Vec<StandIn>,
) -> Result<Value, String> {
    let (since, ended) = match crashed(adb, app) {
        Ok((since, ended)) => (since, Ok(ended)),
        Err(e) => (String::new(), Err(e)),
    };
    let read = || {
        let (entries, cut) = entries(adb, app, DUMP)?;
        // An older entry can name an earlier process with the same pid, and an ANR isn't the crash.
        let crash = |e: &&sim_core::dropbox::Entry| e.time.as_str() >= since.as_str() && e.kind != sim_core::dropbox::Kind::Anr;
        let pids = entries.iter().filter(crash).filter_map(|e| e.pid).collect();
        Ok(((entries, cut), pids))
    };
    let poll = Poll { limit, interval: POLL };
    let ((mut entries, cut), mut answer) = crash_drain::drain(clock, poll, ended, read, crate::progress::call_canceled)?;
    if !entries.is_empty() {
        repeat(&mut entries, &stand_ins());
    }
    if details {
        answer["details"] = detailed(&mut entries, &cut, DUMP);
    }
    answer["reports"] = listing(entries, &cut, DUMP);
    Ok(answer)
}

/// The processes the device's crash log says crashed in the last [`crash_drain::WINDOW`], and when
/// that began by the device's clock, as DropBox writes a time.
fn crashed(adb: &sim_android::apps::Adb, app: Option<&str>) -> Result<(String, Vec<crash_drain::Ended>), String> {
    let line = format!(
        "s=$(($(date +%s) - {})); date -d \"@$s\" '+%Y-%m-%d %H:%M:%S' && logcat -b crash -d -v raw -T \"$s.0\"",
        crash_drain::WINDOW.as_secs()
    );
    let (ok, out) = adb.shell_output(&line, DUMP.timeout)?;
    let Some((since, log)) = out.split_once('\n').filter(|_| ok) else {
        return Err(format!("the device's crash log can't be read: {}", out.trim()));
    };
    let ours = |process: &str| app.is_none_or(|a| process.strip_prefix(a).is_some_and(|rest| rest.is_empty() || rest.starts_with(':')));
    let ended = crash_drain::android_ended(log).into_iter().filter(|e| ours(&e.process)).collect();
    Ok((since.trim().to_owned(), ended))
}

/// The device's crash reports over `adb`, newest first; `app`'s alone when given. Each DropBox
/// tag is read by its own `dumpsys`, so one tag's large entries (an ANR's stacks) can't push the
/// others past [`DUMP`]'s cap. A tag whose dump was cut there (DropBox prints oldest first, so
/// its newest entries are the ones missing) puts a line starting `incomplete:` first in the list.
/// `stand_ins` reads the apps' stand-ins, only when there is a crash to put them in.
fn reports(
    adb: &sim_android::apps::Adb,
    app: Option<&str>,
    details: bool,
    limits: sim_android::procs::ExecLimits,
    stand_ins: impl FnOnce() -> Vec<StandIn>,
) -> Result<Value, String> {
    let (mut entries, cut) = entries(adb, app, limits)?;
    if !entries.is_empty() {
        repeat(&mut entries, &stand_ins());
    }
    Ok(if details { detailed(&mut entries, &cut, limits) } else { listing(entries, &cut, limits) })
}

/// [`listing`] with `details` (#5874): each report as `failures_watch` answers it, its text included,
/// as no host file has it. The note is an entry too, of kind `incomplete`.
fn detailed(entries: &mut [sim_core::dropbox::Entry], cut: &[&str], limits: sim_android::procs::ExecLimits) -> Value {
    entries.sort_by(|a, b| b.time.cmp(&a.time));
    let note = (!cut.is_empty()).then(|| {
        json!({"at": null, "kind": "incomplete", "tag": null, "process": null, "pid": null, "package": null, "summary": incomplete(cut, limits)})
    });
    Value::Array(note.into_iter().chain(entries.iter().map(failure)).collect())
}

/// Puts each of `stand_ins` that an entry's app had used by the time it crashed above the entry's
/// text, as one more of its `Key: value` headers.
fn repeat(entries: &mut [sim_core::dropbox::Entry], stand_ins: &[StandIn]) {
    for e in entries {
        let used = stand_ins.iter().filter(|s| e.is_of(&s.app) && s.is_before(&e.time));
        let headers: String = used.map(|s| s.header() + "\n").collect();
        e.text.insert_str(0, &headers);
    }
}

/// The list `reports` answers: `entries` newest first across tags, as one dump of every tag would
/// sort them, after the note when some `cut` tag's dump reached `limits`' cap.
fn listing(mut entries: Vec<sim_core::dropbox::Entry>, cut: &[&str], limits: sim_android::procs::ExecLimits) -> Value {
    entries.sort_by(|a, b| b.time.cmp(&a.time));
    let note = (!cut.is_empty()).then(|| Value::String(incomplete(cut, limits)));
    let reports = entries.into_iter().map(|e| Value::String(e.report()));
    Value::Array(note.into_iter().chain(reports).collect())
}

/// The entries of one tag's dump `out`, `app`'s alone when given.
fn parsed(out: &str, app: Option<&str>) -> Vec<sim_core::dropbox::Entry> {
    sim_core::dropbox::parse(out).into_iter().filter(|e| app.is_none_or(|a| e.is_of(a))).collect()
}

/// Every crash entry DropBox holds (`app`'s alone when given), in no order, and the tags whose
/// dumps reached [`DUMP`]'s cap.
pub(crate) fn entries(
    adb: &sim_android::apps::Adb,
    app: Option<&str>,
    limits: sim_android::procs::ExecLimits,
) -> Result<(Vec<sim_core::dropbox::Entry>, Vec<&'static str>), String> {
    entries_and_guest(adb, app, limits, false).map(|(entries, cut, _)| (entries, cut))
}

/// [`entries`], and with `guest` the guest's boot and clock, read by the last tag's command before
/// its dump: no entry read before it is later than that clock.
fn entries_and_guest(
    adb: &sim_android::apps::Adb,
    app: Option<&str>,
    limits: sim_android::procs::ExecLimits,
    guest: bool,
) -> Result<(Vec<sim_core::dropbox::Entry>, Vec<&'static str>, Guest), String> {
    let mut said = Guest::default();
    let mut cut = Vec::new();
    let mut entries = Vec::new();
    for (i, tag) in sim_core::dropbox::TAGS.iter().enumerate() {
        let ran = if guest && i + 1 == sim_core::dropbox::TAGS.len() {
            let script = format!("{GUEST_COMMAND}; exec dumpsys dropbox --print \"$1\"");
            let mut ran = adb.exec("sh", &["-c", script.as_str(), "sh", tag].map(str::to_owned), &[], limits)?;
            let (line, dump) = ran.stdout.split_once('\n').unwrap_or((&ran.stdout, ""));
            said = Guest::parse(line);
            ran.stdout = dump.to_owned();
            ran
        } else {
            adb.exec("dumpsys", &["dropbox", "--print", tag].map(str::to_owned), &[], limits)?
        };
        if ran.exit_code.is_some_and(|c| c != 0) && ran.stdout.trim().is_empty() {
            return Err(format!("dumpsys dropbox --print {tag} failed: {}", ran.stderr.trim()));
        }
        if ran.truncated {
            cut.push(*tag);
        }
        entries.extend(parsed(&ran.stdout, app));
    }
    Ok((entries, cut, said))
}

/// The longest one `failures_watch` call waits.
const MAX_WAIT: Duration = Duration::from_secs(60);

/// How often a waiting call reads DropBox again.
const POLL: Duration = Duration::from_millis(2000);

/// `failures_watch` for the running device `d` (#2469): the crashes, ANRs and native crashes
/// DropBox filed after `cursor`, waiting up to `wait_ms` for one.
pub(crate) fn failures_watch(android: &Android, d: &sim_android::Device, p: &Value) -> Result<Value, String> {
    let app = watched_app(p)?;
    let adb = d.adb(android)?;
    watch(&adb, app, p, POLL)
}

/// The app `crash_reports` or `failures_watch` is for, if one is named.
fn watched_app(p: &Value) -> Result<Option<&str>, String> {
    str_param(p, "bundle_id").map(sim_android::apps::package_name).transpose()
}

/// `failures_watch`'s cursor and how long it may wait, as [`watch`] reads them.
fn feed_request(p: &Value) -> Result<(Option<sim_core::failure_feed::Cursor>, Duration), String> {
    let cursor = str_param(p, "cursor").map(sim_core::failure_feed::Cursor::parse).transpose()?;
    let wait = match p.get("wait_ms") {
        None | Some(Value::Null) => Duration::ZERO,
        Some(v) => Duration::from_millis(v.as_u64().ok_or_else(|| format!("`wait_ms` must be a whole number of milliseconds, not {v}"))?),
    }
    .min(MAX_WAIT);
    Ok((cursor, wait))
}

/// What `failures_watch` refuses by its parameters alone, in the order the handler reads them
/// ([`crate::android::EARLY`]).
pub(crate) fn failures_watch_request(p: &Value) -> Result<(), String> {
    watched_app(p)?;
    feed_request(p).map(drop)
}

fn watch(adb: &sim_android::apps::Adb, app: Option<&str>, p: &Value, poll: Duration) -> Result<Value, String> {
    use sim_core::failure_feed::page;
    let (cursor, wait) = feed_request(p)?;
    let deadline = Instant::now() + wait;
    let mut from = cursor;
    loop {
        let (all, cut, guest) = entries_and_guest(adb, app, DUMP, true)?;
        let got = page(all, from.as_ref(), &guest);
        // Without a cursor the first call only starts the feed; a wait there would watch for nothing.
        let started = from.is_none();
        let now = Instant::now();
        if started || !got.failures.is_empty() || got.gap || got.rebooted || now >= deadline {
            let failures: Vec<Value> = got.failures.iter().map(failure).collect();
            let mut out = json!({"cursor": got.cursor.encode(), "failures": failures});
            if got.gap {
                out["missed_possible"] = Value::Bool(true);
            }
            if got.rebooted {
                out["rebooted"] = Value::Bool(true);
            }
            if !cut.is_empty() {
                out["incomplete"] = Value::String(format!(
                    "{} Failures of {} after the cursor may be missing and the feed can't read past the cap: read the app's logcat \
                     (`logs`) for them",
                    incomplete(&cut, DUMP),
                    if cut.len() == 1 { "that tag" } else { "those tags" }
                ));
            }
            return Ok(out);
        }
        from = Some(got.cursor);
        std::thread::sleep(poll.min(deadline - now));
    }
}

/// One failure as the feed answers it.
fn failure(e: &sim_core::dropbox::Entry) -> Value {
    use sim_core::dropbox::Kind;
    let kind = match e.kind {
        Kind::Crash => "crash",
        Kind::Anr => "anr",
        Kind::Native => "native_crash",
    };
    json!({"at": e.time, "kind": kind, "tag": e.tag, "process": e.process, "pid": e.pid, "package": e.package, "summary": e.summary, "report": e.report()})
}

/// The note a list whose `cut` tags' dumps reached `limits`' cap starts with.
fn incomplete(cut: &[&str], limits: sim_android::procs::ExecLimits) -> String {
    let cap = limits.max_bytes;
    let size = if cap >> 20 << 20 == cap {
        format!("{} MiB", cap >> 20)
    } else if cap >> 10 << 10 == cap {
        format!("{} KiB", cap >> 10)
    } else {
        format!("{cap} bytes")
    };
    format!(
        "incomplete: `dumpsys dropbox --print` printed more than {size} for {}, so the newest reports of {} are missing",
        cut.join(", "),
        if cut.len() == 1 { "that tag" } else { "those tags" }
    )
}

#[cfg(all(test, unix))]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::android_logs::tests::GuestRig;

    const SERIAL: &str = "emulator-5554";

    /// A cap the cut test passes instead of building a dump past [`DUMP`]'s 16 MiB.
    const CUT: sim_android::procs::ExecLimits = sim_android::procs::ExecLimits { timeout: Duration::from_secs(30), max_bytes: 64 << 10 };

    /// One app crash per tag the loop asks for, as each `dumpsys dropbox --print <tag>` prints it.
    fn dropbox(rig: &GuestRig) {
        let entry = |time: &str, tag: &str, process: &str, pid: u32, what: &str| {
            format!(
                "Drop box contents: 3 entries\nMax entries: 1000\nSearching for: {tag}\n\n========================================\n\
                 {time} {tag} (text, 300 bytes)\nProcess: {process}\nPID: {pid}\nPackage: {process} v1 (1.0)\n\n{what}\n\tat a.b.C.d(C.kt:1)\n\n"
            )
        };
        rig.guest_file(
            "dropbox.data_app_crash",
            &entry("2026-11-29 10:15:42", "data_app_crash", "com.example.app", 4321, "java.lang.RuntimeException: boom"),
        );
        rig.guest_file(
            "dropbox.system_app_crash",
            &entry("2026-11-29 10:16:00", "system_app_crash", "com.android.systemui", 900, "java.lang.Error: ui"),
        );
        let anr = "Drop box contents: 3 entries\nMax entries: 1000\nSearching for: data_app_anr\n\n========================================\n\
                   2026-11-29 09:00:00 data_app_anr (text, 100 bytes)\nProcess: com.example.app\nPID: 4000\nSubject: Broadcast of Intent\n\nCPU usage\n";
        rig.guest_file("dropbox.data_app_anr", anr);
        booted(rig, "", "2026-11-29 11:00:00");
    }

    /// The fake guest's boot id (none when empty) and clock. Its other programs `cat` files too.
    fn booted(rig: &GuestRig, boot: &str, now: &str) {
        rig.guest_program("cat", &format!("case \"$1\" in\n*/boot_id) echo '{boot}';;\n*) exec /bin/cat \"$@\";;\nesac\n"));
        rig.guest_program("date", &format!("echo '{now}'\n"));
    }

    #[test]
    fn every_crash_comes_back_newest_first_as_a_report() {
        let rig = GuestRig::new("crash-all");
        dropbox(&rig);
        let got = reports(&rig.adb(SERIAL), None, false, DUMP, Vec::new).expect("reports");
        let firsts: Vec<&str> =
            got.as_array().expect("list").iter().map(|r| r.as_str().expect("string").lines().next().unwrap_or("")).collect();
        assert_eq!(
            firsts,
            [
                "2026-11-29 10:16:00 system_app_crash com.android.systemui pid 900: java.lang.Error: ui",
                "2026-11-29 10:15:42 data_app_crash com.example.app pid 4321: java.lang.RuntimeException: boom",
                "2026-11-29 09:00:00 data_app_anr com.example.app pid 4000: Broadcast of Intent",
            ]
        );
        // One dumpsys per crash tag, each its own adb call (and its own cap).
        let asked = rig.guest_calls();
        let dumps: Vec<&String> = asked.iter().filter(|c| c.starts_with("dumpsys ")).collect();
        let want: Vec<String> = sim_core::dropbox::TAGS.iter().map(|t| format!("dumpsys dropbox --print {t}")).collect();
        assert_eq!(dumps, want.iter().collect::<Vec<_>>(), "{asked:?}");
        assert_eq!(rig.adb_calls().len(), sim_core::dropbox::TAGS.len(), "{:?}", rig.adb_calls());
    }

    /// A clock that moves only when a wait sleeps, calling the function it holds each time.
    struct Slept<F: FnMut()>(Instant, Duration, F);

    impl<F: FnMut()> Clock for Slept<F> {
        fn now(&self) -> Instant {
            self.0 + self.1
        }
        fn sleep(&mut self, d: Duration) {
            self.1 += d;
            (self.2)();
        }
    }

    /// The guest's clock: the window began at 10:15:00.
    fn window(rig: &GuestRig) {
        rig.guest_program("date", "case \"$1\" in -d) echo '2026-11-29 10:15:00';; *) echo 1000000;; esac\n");
    }

    #[test]
    fn a_wait_ends_once_dropbox_has_every_crash_of_the_crash_log() {
        let rig = GuestRig::new("crash-drain");
        window(&rig);
        let java = |pid: u32| format!("FATAL EXCEPTION: main\nProcess: com.example.app, PID: {pid}\njava.lang.RuntimeException: boom\n");
        rig.guest_file("logcat.txt", &java(4321));
        let limit = Duration::from_secs(10);
        let mut clock = Slept(Instant::now(), Duration::ZERO, || dropbox(&rig));
        let got = drained(&mut clock, limit, &rig.adb(SERIAL), None, false, Vec::new).expect("drained");
        assert_eq!((&got["pending"], &got["unreported"]), (&json!(false), &json!([])), "{got}");
        assert_eq!((got["reports"].as_array().map(Vec::len), clock.1), (Some(3), POLL));
        let asked = rig.guest_calls();
        assert!(asked.contains(&"date -d @999880 +%Y-%m-%d %H:%M:%S".to_owned()), "{asked:?}");
        assert!(asked.contains(&"logcat -b crash -d -v raw -T 999880.0".to_owned()), "{asked:?}");

        // Pid 4000's only entry is from before the window: another process's, so this crash is unreported.
        window(&rig); // `dropbox` put its own `date` there.
        rig.guest_file("logcat.txt", &java(4000));
        let mut clock = Slept(Instant::now(), Duration::ZERO, || {});
        let got = drained(&mut clock, limit, &rig.adb(SERIAL), Some("com.example.app"), false, Vec::new).expect("drained");
        let left = json!([{"pid": 4000, "process": "com.example.app", "reason": "java.lang.RuntimeException: boom"}]);
        assert_eq!((&got["pending"], &got["unreported"], clock.1), (&json!(true), &left, limit), "{got}");
        // It is another app's.
        let got = drained(&mut clock, limit, &rig.adb(SERIAL), Some("com.example"), false, Vec::new).expect("drained");
        assert_eq!((&got["pending"], &got["reports"], clock.1), (&json!(false), &json!([]), limit), "{got}");
    }

    #[test]
    fn a_crash_log_that_cant_be_read_leaves_pending_unknown() {
        let rig = GuestRig::new("crash-drain-unknown");
        dropbox(&rig);
        window(&rig);
        rig.guest_program("logcat", "echo 'no such buffer'; exit 1\n");
        let mut clock = Slept(Instant::now(), Duration::ZERO, || {});
        let got = drained(&mut clock, Duration::from_secs(10), &rig.adb(SERIAL), None, false, Vec::new).expect("reports");
        assert_eq!((&got["pending"], got["reports"].as_array().map(Vec::len), clock.1), (&Value::Null, Some(3), Duration::ZERO));
        assert!(got["pending_unknown"].as_str().is_some_and(|w| w.contains("no such buffer")), "{got}");
    }

    /// `details` (#5874) lists the default's reports, in its order, as `failures_watch` answers each.
    #[test]
    fn details_are_the_feeds_entries_of_the_same_reports() {
        let rig = GuestRig::new("crash-details");
        dropbox(&rig);
        let adb = rig.adb(SERIAL);
        for app in [None, Some("com.example.app")] {
            let plain = reports(&adb, app, false, DUMP, Vec::new).expect("reports");
            let details = reports(&adb, app, true, DUMP, Vec::new).expect("details");
            let texts: Vec<_> = details.as_array().expect("list").iter().map(|e| e["report"].clone()).collect();
            assert_eq!(json!(texts), plain);
            let mut feed: Vec<Value> = entries(&adb, app, DUMP).expect("entries").0.iter().map(failure).collect();
            feed.sort_by(|a, b| b["at"].as_str().cmp(&a["at"].as_str()));
            assert_eq!(details, json!(feed));
        }
        let ours = &reports(&adb, Some("com.example.app"), true, DUMP, Vec::new).expect("details")[0];
        assert_eq!((&ours["kind"], &ours["package"], &ours["pid"]), (&json!("crash"), &json!("com.example.app"), &json!(4321)), "{ours}");
        // With a wait the list stays text, and the entries are beside it.
        let got = drained(&mut HostClock, Duration::ZERO, &adb, None, true, Vec::new).expect("drained");
        assert_eq!(got["reports"], reports(&adb, None, false, DUMP, Vec::new).expect("reports"));
        assert_eq!(got["details"], reports(&adb, None, true, DUMP, Vec::new).expect("details"));
    }

    #[test]
    fn a_tag_cut_at_its_cap_says_the_list_is_incomplete_and_the_other_tags_still_come_back() {
        let rig = GuestRig::new("crash-cut");
        dropbox(&rig);
        // An ANR dump past the cap: its own tag is cut, the crashes after it in TAGS are whole.
        let anr = "========================================\n2026-11-29 09:00:00 data_app_anr (text, 100 bytes)\nProcess: com.example.app\nPID: 4000\nSubject: Input dispatching timed out\n\n";
        let stack = "  at a.b.C.d(C.kt:1)\n".repeat(CUT.max_bytes / 20 + 10);
        rig.guest_file("dropbox.data_app_anr", &format!("{anr}{stack}"));
        let got = reports(&rig.adb(SERIAL), None, false, CUT, Vec::new).expect("reports");
        let entries = reports(&rig.adb(SERIAL), None, true, CUT, Vec::new).expect("details");
        assert_eq!((&entries[0]["kind"], &entries[0]["summary"]), (&json!("incomplete"), &got[0]), "the note is an entry");
        assert_eq!(entries.as_array().map(Vec::len), got.as_array().map(Vec::len));
        let list = got.as_array().expect("list");
        assert_eq!(
            list[0].as_str(),
            Some(
                "incomplete: `dumpsys dropbox --print` printed more than 64 KiB for data_app_anr, so the newest reports of that tag are missing"
            )
        );
        assert!(list.iter().any(|r| r.as_str().is_some_and(|r| r.starts_with("2026-11-29 10:16:00 system_app_crash "))), "a later tag");
        // An app's list keeps the note: what it misses may be the app's. Checked on the pure
        // listing, without another seven guest calls.
        let dump = |tag: &str, process: &str| {
            format!(
                "========================================\n2026-11-29 10:16:00 {tag} (text, 300 bytes)\nProcess: {process}\nPID: 900\n\nboom\n\n"
            )
        };
        let both = format!("{}{}", dump("system_app_crash", "com.android.systemui"), dump("data_app_crash", "com.example.app"));
        let mine = listing(parsed(&both, Some("com.android.systemui")), &["data_app_anr"], CUT);
        assert_eq!(mine.as_array().map(Vec::len), Some(2), "{mine}");
        assert!(mine[0].as_str().is_some_and(|n| n.starts_with("incomplete: ")), "{}", mine[0]);
        assert_eq!(incomplete(&["a", "b"], CUT).rsplit(" of ").next(), Some("those tags are missing"));
    }

    #[test]
    fn an_app_gets_its_own_crashes_and_a_device_with_none_an_empty_list() {
        let rig = GuestRig::new("crash-app");
        dropbox(&rig);
        let mine = reports(&rig.adb(SERIAL), Some("com.example.app"), false, DUMP, Vec::new).expect("reports");
        assert_eq!(mine.as_array().map(Vec::len), Some(2), "{mine}");
        assert!(mine.as_array().expect("list").iter().all(|r| r.as_str().is_some_and(|r| r.contains(" com.example.app pid "))), "{mine}");
        let empty = GuestRig::new("crash-none");
        assert_eq!(reports(&empty.adb(SERIAL), None, false, DUMP, Vec::new), Ok(json!([])));
    }

    #[test]
    fn a_crash_repeats_what_its_app_had_used_that_the_device_stands_in_for() {
        let rig = GuestRig::new("crash-standins");
        dropbox(&rig);
        let log = "11-29 10:15:40.000  4321  4321 W GooglePlayServicesUtil: com.example.app requires Google Play services, but they are missing.\n\
                   11-29 10:15:41.000  4321  4321 W GooglePlayServicesUtil: com.example.app requires Google Play services, but they are missing.\n\
                   11-29 10:15:50.000  4400  4400 W SystemServiceRegistry: No service published for: face\n";
        let stand_ins = || {
            let mut found = sim_core::stand_ins::find(log.lines(), true, |_| Some("com.example.app".into()));
            sim_core::stand_ins::date(&mut found, "2026-11-29");
            assert_eq!(found.len(), 2);
            found
        };
        let got = reports(&rig.adb(SERIAL), None, false, DUMP, stand_ins).expect("reports");
        let list: Vec<&str> = got.as_array().expect("list").iter().filter_map(Value::as_str).collect();
        let told = |r: &str| r.lines().filter(|l| l.starts_with("Stand-in: ")).map(str::to_owned).collect::<Vec<_>>();
        // The system app's crash, and the app's ANR from before it asked for anything.
        assert_eq!((told(list[0]), told(list[2])), (vec![], vec![]), "{list:?}");
        let mut lines = list[1].lines();
        assert_eq!(lines.next(), Some("2026-11-29 10:15:42 data_app_crash com.example.app pid 4321: java.lang.RuntimeException: boom"));
        let header = lines.next().expect("header");
        assert!(header.starts_with("Stand-in: Google Play services: ") && header.ends_with("(2026-11-29 10:15:40.000)"), "{header}");
        assert_eq!(told(list[1]).len(), 1, "one line however often it asked, and none for what came after the crash");
        // The report still reads back as its entry.
        let back = sim_core::dropbox::Entry::from_report(list[1]).expect("entry");
        assert_eq!((back.package.as_deref(), back.pid), (Some("com.example.app"), Some(4321)));
        // No crash: the log isn't read.
        let empty = GuestRig::new("crash-standins-none");
        assert_eq!(reports(&empty.adb(SERIAL), None, false, DUMP, || panic!("read the log")), Ok(json!([])));
    }

    #[test]
    fn a_watch_starts_at_now_then_answers_only_what_came_after() {
        let rig = GuestRig::new("crash-watch");
        dropbox(&rig);
        let none = Duration::from_millis(1);
        let first = watch(&rig.adb(SERIAL), None, &json!({}), none).expect("first");
        assert_eq!(first["failures"], json!([]));
        let cursor = first["cursor"].as_str().expect("cursor").to_owned();
        assert_eq!(cursor, "f2|2026-11-29 10:16:00|system_app_crash:1");
        // Nothing new: an empty page and the same cursor, after the wait runs out.
        let quiet = watch(&rig.adb(SERIAL), None, &json!({"cursor": cursor, "wait_ms": 20}), none).expect("quiet");
        assert_eq!(quiet, json!({"cursor": cursor, "failures": []}));
        // A crash filed since.
        let crash = "========================================\n2026-11-29 10:20:00 data_app_crash (text, 300 bytes)\nProcess: com.example.app\nPID: 77\n\
                     java.lang.IllegalStateException: late\n\tat a.b.C.d(C.kt:1)\n\n";
        rig.guest_file("dropbox.data_app_crash", crash);
        let got = watch(&rig.adb(SERIAL), None, &json!({"cursor": cursor}), none).expect("got");
        let failures = got["failures"].as_array().expect("list");
        assert_eq!(failures.len(), 1, "{got}");
        assert_eq!((failures[0]["kind"].as_str(), failures[0]["pid"].as_u64()), (Some("crash"), Some(77)));
        assert_eq!(failures[0]["at"], "2026-11-29 10:20:00");
        assert!(failures[0]["report"].as_str().is_some_and(|r| r.contains("IllegalStateException: late")), "{got}");
        let again = watch(&rig.adb(SERIAL), None, &json!({"cursor": got["cursor"]}), none).expect("again");
        assert_eq!(again["failures"], json!([]));
    }

    #[test]
    fn a_watch_wakes_when_a_crash_lands_inside_its_wait_and_filters_by_app() {
        let rig = GuestRig::new("crash-watch-wait");
        dropbox(&rig);
        let cursor = watch(&rig.adb(SERIAL), None, &json!({}), Duration::from_millis(1)).expect("first")["cursor"].clone();
        let late = "========================================\n2026-11-29 10:30:00 system_app_anr (text, 100 bytes)\nProcess: com.android.systemui\nPID: 900\nSubject: Input dispatching timed out\n\n";
        rig.guest_file("dropbox.system_app_anr", late);
        // The app's own watch doesn't see the system app's ANR; the device's does, at once.
        let mine = watch(&rig.adb(SERIAL), Some("com.example.app"), &json!({"cursor": cursor, "wait_ms": 10}), Duration::from_millis(1))
            .expect("mine");
        assert_eq!(mine["failures"], json!([]));
        let all = watch(&rig.adb(SERIAL), None, &json!({"cursor": cursor, "wait_ms": 60000}), Duration::from_millis(1)).expect("all");
        assert_eq!(all["failures"][0]["kind"], "anr");
        assert_eq!(all["failures"][0]["package"], Value::Null);
    }

    #[test]
    fn a_watch_refuses_a_cursor_it_didnt_issue_and_a_bad_wait() {
        let rig = GuestRig::new("crash-watch-bad");
        let err = watch(&rig.adb(SERIAL), None, &json!({"cursor": "7"}), POLL).expect_err("cursor");
        assert!(err.contains("failures_watch"), "{err}");
        let err = watch(&rig.adb(SERIAL), None, &json!({"cursor": "f2||", "wait_ms": "soon"}), POLL).expect_err("wait");
        assert!(err.contains("wait_ms"), "{err}");
    }

    #[test]
    fn a_watch_across_a_reboot_says_so_once_and_ends_its_wait() {
        let rig = GuestRig::new("crash-watch-reboot");
        dropbox(&rig);
        booted(&rig, "5a1c-01", "2026-11-29 10:30:00");
        let none = Duration::from_millis(1);
        let first = watch(&rig.adb(SERIAL), None, &json!({}), none).expect("first");
        assert_eq!(first["cursor"], "f3|5a1c-01|2026-11-29 10:16:00|system_app_crash:1");
        // One adb call a tag: the boot id and the clock come with the last one's dump.
        assert_eq!(rig.adb_calls().len(), sim_core::dropbox::TAGS.len(), "{:?}", rig.adb_calls());
        booted(&rig, "5a1c-02", "2026-11-29 10:31:00");
        let got = watch(&rig.adb(SERIAL), None, &json!({"cursor": first["cursor"], "wait_ms": 60000}), none).expect("rebooted");
        assert_eq!(got, json!({"cursor": "f3|5a1c-02|2026-11-29 10:16:00|system_app_crash:1", "failures": [], "rebooted": true}));
        let next = watch(&rig.adb(SERIAL), None, &json!({"cursor": got["cursor"]}), none).expect("next");
        assert_eq!(next, json!({"cursor": got["cursor"], "failures": []}));
        // A cursor from before boot ids says nothing of a reboot, and gets one.
        let old = watch(&rig.adb(SERIAL), None, &json!({"cursor": "f2|2026-11-29 10:15:42|data_app_crash:1"}), none).expect("old");
        assert_eq!((old["failures"].as_array().map(Vec::len), old.get("rebooted")), (Some(1), None), "{old}");
        assert_eq!(old["cursor"], got["cursor"]);
    }

    #[test]
    fn a_watch_whose_clock_went_back_says_failures_may_be_missed_and_goes_on_from_now() {
        let rig = GuestRig::new("crash-watch-clock");
        dropbox(&rig);
        let none = Duration::from_millis(1);
        let cursor = watch(&rig.adb(SERIAL), None, &json!({}), none).expect("first")["cursor"].clone();
        booted(&rig, "", "2026-11-29 09:30:00");
        let got = watch(&rig.adb(SERIAL), None, &json!({"cursor": cursor, "wait_ms": 60000}), none).expect("set back");
        assert_eq!(got, json!({"cursor": "f2|2026-11-29 09:00:00|data_app_anr:1", "failures": [], "missed_possible": true}));
        let crash = "========================================\n2026-11-29 09:40:00 data_app_crash (text, 300 bytes)\nProcess: com.example.app\nPID: 77\n\nlate\n\n";
        rig.guest_file("dropbox.data_app_crash", crash);
        booted(&rig, "", "2026-11-29 09:40:01");
        let next = watch(&rig.adb(SERIAL), None, &json!({"cursor": got["cursor"]}), none).expect("next");
        assert_eq!((next["failures"][0]["at"].as_str(), next.get("missed_possible")), (Some("2026-11-29 09:40:00"), None), "{next}");
    }
}
