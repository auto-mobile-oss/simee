//! An Android device's crash reports as its DropBoxManager keeps them: what `dumpsys dropbox
//! --print <tag>` prints for the crash tags ([`TAGS`]), read into [`Entry`]s, and each entry as
//! one report string, the shape iOS's `crash_reports` answers (a list of strings, newest first).
//!
//! `dumpsys dropbox` matches an entry only when every search word matches it (a tag or part of
//! the date), so one call can't ask for two tags: the caller runs one per tag, and [`parse`] reads
//! an output (or several back to back).
//!
//! What one call prints (DropBoxManagerService's `dump`): a preamble (`Drop box contents: N
//! entries`, `Max entries: ...`, `Searching for: <tag>`), then each entry as a line of `=`, a
//! header (`2026-11-29 10:15:42 data_app_crash (text, 1234 bytes)`, the time in the guest's local
//! zone, with milliseconds on newer images) and the entry's text, then `(No entries found.)` when
//! none matched. A binary entry (`data`) prints its file's path instead of text and is skipped.

/// The DropBox tags that hold crashes: an app's Java crash, ANR and native crash (the activity
/// manager's report of a tombstone in an app process), the same for system apps, and the native
/// tombstone text images before Android 12 file (later ones file it as a protobuf, which `--print`
/// doesn't show as text; the app's own `*_native_crash` entry still names it).
pub const TAGS: &[&str] = &[
    "data_app_crash",
    "data_app_anr",
    "data_app_native_crash",
    "system_app_crash",
    "system_app_anr",
    "system_app_native_crash",
    "SYSTEM_TOMBSTONE",
];

/// The line DropBox prints before each entry.
const SEPARATOR: &str = "========================================";

/// What kind of crash an entry records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// An uncaught Java or Kotlin exception.
    Crash,
    /// An app not responding.
    Anr,
    /// A native crash (a tombstone).
    Native,
}

impl Kind {
    /// The kind a DropBox tag records; `None` for a tag that isn't a crash's.
    pub fn of(tag: &str) -> Option<Kind> {
        if tag == "SYSTEM_TOMBSTONE" || tag.ends_with("_native_crash") {
            Some(Kind::Native)
        } else if tag.ends_with("_anr") {
            Some(Kind::Anr)
        } else if tag.ends_with("_crash") {
            Some(Kind::Crash)
        } else {
            None
        }
    }
}

/// One crash DropBox kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// When it was filed, as DropBox printed it (`YYYY-MM-DD HH:MM:SS[.mmm]`, the guest's zone).
    pub time: String,
    pub tag: String,
    pub kind: Kind,
    /// The crashed process's name (`Process:`, or a tombstone's `>>> name <<<`).
    pub process: Option<String>,
    pub pid: Option<u32>,
    /// The app's package (`Package: <name> v<code> (<version>)`), when the report names one.
    pub package: Option<String>,
    /// One line that says what happened: the exception, the ANR's subject, the fatal signal.
    pub summary: Option<String>,
    /// The entry's text, as DropBox printed it.
    pub text: String,
}

impl Entry {
    /// Whether the crash was in `package`'s app: its package, or a process of it (`<package>` or
    /// `<package>:<name>`).
    pub fn is_of(&self, package: &str) -> bool {
        self.package.as_deref() == Some(package)
            || self.process.as_deref().is_some_and(|p| p == package || p.strip_prefix(package).is_some_and(|r| r.starts_with(':')))
    }

    /// The entry as one report: a first line with when, what and where (`<time> <tag> <process>
    /// pid <pid>: <summary>`, each part present when known), then the entry's text.
    pub fn report(&self) -> String {
        let mut head = format!("{} {}", self.time, self.tag);
        if let Some(process) = &self.process {
            head.push(' ');
            head.push_str(process);
        }
        if let Some(pid) = self.pid {
            head.push_str(&format!(" pid {pid}"));
        }
        if let Some(summary) = &self.summary {
            head.push_str(": ");
            head.push_str(summary);
        }
        format!("{head}\n{}", self.text)
    }
}

impl Entry {
    /// The inverse of [`Entry::report`]: the entry a report's first line and text say, with the
    /// same time, tag, process, pid, summary and text. The package isn't in the first line; it is
    /// read back from the text's `Package:` header when there is one. `None` for text whose first
    /// line isn't a crash report's (a note such as `incomplete: ...`, or another tag's).
    pub fn from_report(report: &str) -> Option<Entry> {
        let (head, text) = report.split_once('\n').unwrap_or((report, ""));
        let mut words = head.splitn(3, ' ');
        let (date, clock, rest) = (words.next()?, words.next()?, words.next()?);
        if !is_date(date) || !is_clock(clock) {
            return None;
        }
        // The summary may hold `: ` itself; the process and tag never do.
        let (left, summary) = match rest.split_once(": ") {
            Some((l, s)) => (l, Some(s.to_owned())),
            None => (rest, None),
        };
        let mut parts = left.split_whitespace();
        let tag = parts.next()?;
        let kind = Kind::of(tag)?;
        let mut process = None;
        let mut pid = None;
        while let Some(word) = parts.next() {
            if word == "pid" {
                pid = parts.next().and_then(|p| p.parse().ok());
            } else {
                process = Some(word.to_owned());
            }
        }
        let package = text
            .lines()
            .take_while(|l| !l.trim().is_empty())
            .find_map(|l| l.strip_prefix("Package: "))
            .and_then(|v| v.split_whitespace().next())
            .map(str::to_owned);
        Some(Entry { time: format!("{date} {clock}"), tag: tag.to_owned(), kind, process, pid, package, summary, text: text.to_owned() })
    }
}

/// The crash entries in `out` (one or more `dumpsys dropbox --print` outputs back to back), newest
/// first. Entries of other tags, binary entries and entries whose contents are gone are left out.
pub fn parse(out: &str) -> Vec<Entry> {
    let mut entries = Vec::new();
    let mut lines = out.lines().peekable();
    while let Some(line) = lines.next() {
        if line.trim_end() != SEPARATOR {
            continue;
        }
        let Some(header) = lines.next() else { break };
        let mut body = Vec::new();
        while let Some(next) = lines.peek() {
            if next.trim_end() == SEPARATOR || next.starts_with("Drop box contents:") {
                break;
            }
            body.push(lines.next().unwrap_or_default());
        }
        if let Some(entry) = entry(header, &body) {
            entries.push(entry);
        }
    }
    // The times sort as text; a stable sort keeps DropBox's own order within one second.
    entries.sort_by(|a, b| b.time.cmp(&a.time));
    entries
}

/// One entry from its header line and the lines after it.
fn entry(header: &str, body: &[&str]) -> Option<Entry> {
    let mut words = header.split_whitespace();
    let (date, clock, tag) = (words.next()?, words.next()?, words.next()?);
    if !is_date(date) || !is_clock(clock) {
        return None;
    }
    let kind = Kind::of(tag)?;
    // `(text, N bytes)` or `(compressed text, N bytes)`; `(data, ...)`, `(no file)` and `(contents
    // lost)` have no text to read.
    let rest = header[header.find(tag)? + tag.len()..].trim();
    if !(rest.starts_with("(text") || rest.starts_with("(compressed text")) {
        return None;
    }
    let mut end = body.len();
    while end > 0 && body[end - 1].trim().is_empty() {
        end -= 1;
    }
    let body = &body[..end];
    let text = body.join("\n");
    let mut e =
        Entry { time: format!("{date} {clock}"), tag: tag.to_owned(), kind, process: None, pid: None, package: None, summary: None, text };
    // The activity manager's headers (`Key: value`) run to the first blank line.
    let headers = body.iter().take_while(|l| !l.trim().is_empty()).count();
    for line in &body[..headers] {
        let Some((key, value)) = line.split_once(": ") else { continue };
        let value = value.trim();
        match key {
            "Process" => e.process = Some(value.to_owned()),
            "PID" => e.pid = value.parse().ok(),
            "Package" => e.package = value.split_whitespace().next().map(str::to_owned),
            "Subject" if kind == Kind::Anr => e.summary = Some(value.to_owned()),
            _ => {}
        }
    }
    // A tombstone's `pid: 1234, tid: 1240, name: RenderThread  >>> com.example.app <<<`.
    if let Some(line) = body.iter().find(|l| l.starts_with("pid: ") && l.contains(">>> ")) {
        if e.pid.is_none() {
            e.pid = line["pid: ".len()..].split(',').next().and_then(|p| p.trim().parse().ok());
        }
        if e.process.is_none() {
            e.process = line.split_once(">>> ").and_then(|(_, r)| r.split_once(" <<<")).map(|(name, _)| name.trim().to_owned());
        }
    }
    if e.summary.is_none() {
        e.summary = match kind {
            Kind::Native => body.iter().find(|l| l.starts_with("signal ")).map(|l| l.trim().to_owned()),
            Kind::Crash => body[headers..].iter().map(|l| l.trim()).find(|l| !l.is_empty()).map(str::to_owned),
            Kind::Anr => anr_subject(&body[headers..]),
        };
    }
    Some(e)
}

/// How far into an ANR's text its `Subject:` or `Reason:` line is looked for: newer images start
/// the text with the pressure dumps (`----- Output from /proc/pressure/memory -----`) and put the
/// subject after them.
const ANR_SUBJECT_WINDOW: usize = 4096;

/// An ANR's summary when its headers had no `Subject`: the first `Subject:` (else `Reason:`) line in
/// the first [`ANR_SUBJECT_WINDOW`] bytes of the text after them, else its first non-empty line.
fn anr_subject(rest: &[&str]) -> Option<String> {
    let mut seen = 0;
    let mut reason = None;
    for line in rest {
        if seen >= ANR_SUBJECT_WINDOW {
            break;
        }
        seen += line.len() + 1;
        let line = line.trim();
        if let Some(v) = line.strip_prefix("Subject:") {
            return Some(v.trim().to_owned());
        }
        if reason.is_none() {
            reason = line.strip_prefix("Reason:").map(|v| v.trim().to_owned());
        }
    }
    reason.or_else(|| rest.iter().map(|l| l.trim()).find(|l| !l.is_empty()).map(str::to_owned))
}

/// `YYYY-MM-DD`.
fn is_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10 && b[4] == b'-' && b[7] == b'-' && b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
}

/// `HH:MM:SS`, with or without `.mmm`.
fn is_clock(s: &str) -> bool {
    let (hms, frac) = s.split_once('.').unwrap_or((s, ""));
    let b = hms.as_bytes();
    b.len() == 8
        && b[2] == b':'
        && b[5] == b':'
        && b.iter().enumerate().all(|(i, c)| i == 2 || i == 5 || c.is_ascii_digit())
        && frac.bytes().all(|c| c.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every tag's `dumpsys dropbox --print`, back to back, on a guest with an app crash and an
    /// ANR, a system app crash, an app's native crash, an old image's text tombstone, an empty tag
    /// and a binary entry, laid out as DropBoxManagerService's `dump` prints them.
    const OUT: &str = "\
Drop box contents: 9 entries
Max entries: 1000
Low priority rate limit period: 2000 ms
Low priority tags: {data_app_wtf, keymaster, system_server_wtf, system_app_strictmode, system_app_wtf, system_server_strictmode, data_app_strictmode, netstats}
Searching for: data_app_crash

========================================
2026-11-29 10:15:42 data_app_crash (text, 1534 bytes)
Process: com.example.app
PID: 4321
UID: 10123
Flags: 0x38c8bf46
Package: com.example.app v1 (1.0)
Foreground: Yes
Process-Runtime: 1520
Build: google/sdk_gphone64_arm64/emu64a:15/AE3A.240806.005/12228598:userdebug/dev-keys
Loading-Progress: 1.0
Dropped-Count: 0

java.lang.RuntimeException: boom
\tat com.example.app.MainActivity.onClick(MainActivity.kt:21)
\tat android.view.View.performClick(View.java:7659)

========================================
2026-11-29 10:20:01 data_app_crash (compressed text, 812 bytes)
Process: com.example.app:remote
PID: 4400
UID: 10123
Package: com.example.app v1 (1.0)
Foreground: No

java.lang.IllegalStateException: from the remote process
\tat com.example.app.RemoteService.onBind(RemoteService.kt:9)

Drop box contents: 9 entries
Max entries: 1000
Searching for: data_app_anr

========================================
2026-11-29 10:18:03.512 data_app_anr (text, 40211 bytes)
Process: com.example.zeta
PID: 5100
UID: 10140
Package: com.example.zeta v7 (2.1)
Foreground: Yes
Activity: com.example.zeta/.Main
Subject: Input dispatching timed out (com.example.zeta/com.example.zeta.Main, Waited 5001ms for KeyEvent)

CPU usage from 0ms to 5021ms later:
  42% 5100/com.example.zeta: 40% user + 2% kernel

----- pid 5100 at 2026-11-29 10:18:03 -----
\"main\" prio=5 tid=1 Sleeping

Drop box contents: 9 entries
Max entries: 1000
Searching for: data_app_native_crash

========================================
2026-11-29 09:58:10 data_app_native_crash (text, 2310 bytes)
Process: com.example.app
PID: 4100
UID: 10123
Package: com.example.app v1 (1.0)
Foreground: Yes

*** *** *** *** *** *** *** *** *** *** *** *** *** *** *** ***
Build fingerprint: 'google/sdk_gphone64_arm64/emu64a:15/AE3A.240806.005/12228598:userdebug/dev-keys'
ABI: 'arm64'
pid: 4100, tid: 4100, name: com.example.app  >>> com.example.app <<<
signal 11 (SIGSEGV), code 1 (SEGV_MAPERR), fault addr 0x0000000000000000
Cause: null pointer dereference

Drop box contents: 9 entries
Max entries: 1000
Searching for: system_app_crash

========================================
2026-11-29 08:00:00 system_app_crash (text, 900 bytes)
Process: com.android.systemui
PID: 900
Flags: 0x8be4be4d
Package: com.android.systemui v35 (15)

java.lang.NullPointerException: Attempt to invoke virtual method on a null object reference
\tat com.android.systemui.Foo.bar(Foo.java:1)

Drop box contents: 9 entries
Max entries: 1000
Searching for: system_app_anr

(No entries found.)
Drop box contents: 9 entries
Max entries: 1000
Searching for: system_app_native_crash

(No entries found.)
Drop box contents: 9 entries
Max entries: 1000
Searching for: SYSTEM_TOMBSTONE

========================================
2026-11-28 23:10:00 SYSTEM_TOMBSTONE (compressed text, 4100 bytes)
Build: google/sdk_gphone_x86_64/generic_x86_64:11/RSR1.201013.001/6903271:userdebug/dev-keys
Hardware: ranchu
Revision: 0
Bootloader: unknown
Radio: unknown
Kernel: Linux version 5.4.61

*** *** *** *** *** *** *** *** *** *** *** *** *** *** *** ***
pid: 777, tid: 790, name: RenderThread  >>> /system/bin/mediaserver <<<
signal 6 (SIGABRT), code -1 (SI_QUEUE), fault addr --------
Abort message: 'boom'

========================================
2026-11-28 23:00:00 SYSTEM_TOMBSTONE (data, 2048 bytes)
/data/system/dropbox/SYSTEM_TOMBSTONE@1795000000000.dat.gz

========================================
2026-11-28 22:00:00 SYSTEM_TOMBSTONE (contents lost)

";

    #[test]
    fn a_report_reads_back_as_its_entry() {
        let entries = parse(OUT);
        assert!(entries.len() >= 4);
        for e in &entries {
            assert_eq!(Entry::from_report(&e.report()).as_ref(), Some(e), "{}", e.report());
        }
        // Parts the first line leaves out stay out; a summary with `: ` in it survives.
        let bare = Entry { process: None, pid: None, package: None, summary: Some("a: b".into()), ..entries[0].clone() };
        assert_eq!(Entry::from_report(&Entry { text: "x".into(), ..bare.clone() }.report()).map(|e| e.summary), Some(Some("a: b".into())));
        assert_eq!(Entry::from_report("incomplete: data_app_anr was cut"), None);
        assert_eq!(Entry::from_report("2026-11-29 10:15:42 netstats pid 1"), None, "not a crash tag");
        assert_eq!(Entry::from_report(""), None);
    }

    #[test]
    fn every_crash_tag_is_read_newest_first() {
        let entries = parse(OUT);
        let seen: Vec<(&str, &str)> = entries.iter().map(|e| (e.time.as_str(), e.tag.as_str())).collect();
        assert_eq!(
            seen,
            [
                ("2026-11-29 10:20:01", "data_app_crash"),
                ("2026-11-29 10:18:03.512", "data_app_anr"),
                ("2026-11-29 10:15:42", "data_app_crash"),
                ("2026-11-29 09:58:10", "data_app_native_crash"),
                ("2026-11-29 08:00:00", "system_app_crash"),
                ("2026-11-28 23:10:00", "SYSTEM_TOMBSTONE"),
            ],
            "binary entries and lost contents are left out"
        );
    }

    #[test]
    fn a_java_crash_names_its_process_package_and_exception() {
        let entries = parse(OUT);
        let crash = entries.iter().find(|e| e.time == "2026-11-29 10:15:42").expect("crash");
        assert_eq!(
            (crash.kind, crash.process.as_deref(), crash.pid, crash.package.as_deref(), crash.summary.as_deref()),
            (Kind::Crash, Some("com.example.app"), Some(4321), Some("com.example.app"), Some("java.lang.RuntimeException: boom"))
        );
        assert!(crash.text.starts_with("Process: com.example.app\n") && crash.text.ends_with("(View.java:7659)"), "{}", crash.text);
        assert_eq!(
            crash.report().lines().next(),
            Some("2026-11-29 10:15:42 data_app_crash com.example.app pid 4321: java.lang.RuntimeException: boom")
        );
        assert!(crash.report().ends_with(&crash.text));
    }

    #[test]
    fn an_anr_is_summed_up_by_its_subject_and_a_native_crash_by_its_signal() {
        let entries = parse(OUT);
        let anr = entries.iter().find(|e| e.kind == Kind::Anr).expect("anr");
        assert_eq!(
            anr.summary.as_deref(),
            Some("Input dispatching timed out (com.example.zeta/com.example.zeta.Main, Waited 5001ms for KeyEvent)")
        );
        let native = entries.iter().find(|e| e.tag == "data_app_native_crash").expect("native");
        assert_eq!(
            (native.kind, native.pid, native.summary.as_deref()),
            (Kind::Native, Some(4100), Some("signal 11 (SIGSEGV), code 1 (SEGV_MAPERR), fault addr 0x0000000000000000"))
        );
        // A text tombstone has no activity manager headers: the process and pid are its own line's.
        let tombstone = entries.iter().find(|e| e.tag == "SYSTEM_TOMBSTONE").expect("tombstone");
        assert_eq!(
            (tombstone.process.as_deref(), tombstone.pid, tombstone.package.as_deref(), tombstone.summary.as_deref()),
            (Some("/system/bin/mediaserver"), Some(777), None, Some("signal 6 (SIGABRT), code -1 (SI_QUEUE), fault addr --------"))
        );
    }

    #[test]
    fn an_android_16_anr_that_starts_with_pressure_dumps_is_summed_up_by_its_subject() {
        let out = "========================================\n2026-12-04 10:00:00.000 data_app_anr (text, 900 bytes)\nProcess: dev.rl13.hang\nPID: 5569\n\n\
                   ----- Output from /proc/pressure/memory -----\nsome avg10=0.00 avg60=0.00 avg300=0.00 total=0\n----- End output from /proc/pressure/memory -----\n\n\
                   Subject: Input dispatching timed out (dev.rl13.hang/dev.rl13.hang.MainActivity, Waited 5000ms)\n\n\"main\" prio=5 tid=1 Runnable\n";
        let anr = &parse(out)[0];
        assert_eq!(anr.summary.as_deref(), Some("Input dispatching timed out (dev.rl13.hang/dev.rl13.hang.MainActivity, Waited 5000ms)"));
        // `Reason:` stands in; no subject at all keeps the first line.
        let reason = out.replace("Subject:", "Reason:");
        assert_eq!(
            parse(&reason)[0].summary.as_deref(),
            Some("Input dispatching timed out (dev.rl13.hang/dev.rl13.hang.MainActivity, Waited 5000ms)")
        );
        let none = out.replace("Subject:", "Other:");
        assert_eq!(parse(&none)[0].summary.as_deref(), Some("----- Output from /proc/pressure/memory -----"));
        // A subject past the window is not looked for.
        let far = out.replace("some avg10", &format!("{}some avg10", "x\n".repeat(3000)));
        assert_eq!(parse(&far)[0].summary.as_deref(), Some("----- Output from /proc/pressure/memory -----"));
    }

    #[test]
    fn an_app_owns_its_named_processes_and_no_other_package() {
        let entries = parse(OUT);
        let of = |p: &str| entries.iter().filter(|e| e.is_of(p)).map(|e| e.time.as_str()).collect::<Vec<_>>();
        assert_eq!(of("com.example.app"), ["2026-11-29 10:20:01", "2026-11-29 10:15:42", "2026-11-29 09:58:10"]);
        assert_eq!(of("com.example.zeta"), ["2026-11-29 10:18:03.512"]);
        // A package whose name another's starts with isn't that one.
        assert!(of("com.example").is_empty());
        assert!(of("com.example.ap").is_empty());
    }

    #[test]
    fn nothing_to_read_is_no_entries() {
        assert!(parse("").is_empty());
        assert!(
            parse("Drop box contents: 0 entries\nMax entries: 1000\nSearching for: data_app_crash\n\n(No entries found.)\n").is_empty()
        );
        // A cut-off output (the call's byte cap) keeps what it has; a header with no time is skipped.
        let cut = format!("{SEPARATOR}\n2026-11-29 10:15:42 data_app_crash (text, 10 bytes)\nProcess: a.b\n\njava.lang.Error");
        assert_eq!(parse(&cut).first().and_then(|e| e.summary.clone()).as_deref(), Some("java.lang.Error"));
        assert!(parse(&format!("{SEPARATOR}\nyesterday data_app_crash (text, 1 bytes)\nx\n")).is_empty());
        // Tags that aren't crashes' are left out.
        assert!(parse(&format!("{SEPARATOR}\n2026-11-29 10:15:42 data_app_wtf (text, 1 bytes)\nx\n")).is_empty());
    }

    #[test]
    fn every_tag_is_a_crash_tag() {
        assert_eq!(TAGS.iter().filter_map(|t| Kind::of(t)).count(), TAGS.len(), "every tag is a crash's");
    }
}
