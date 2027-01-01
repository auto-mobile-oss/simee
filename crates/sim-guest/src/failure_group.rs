//! Failure groups (#3344): crashes, ANRs and native crashes from many devices, folded into the
//! groups a developer reads as one bug each. A group's signature is what the failure is (the
//! exception type, the ANR's main-thread stack, the fatal signal) plus its top in-app frames, with
//! addresses, line numbers, lambda indices and hex ids normalized away, so the same bug on two
//! devices or two builds is one group. A stack with no in-app frame is the platform's in any app
//! (idle in the run loop, say), so its signature names the process too. A report whose stack can't be read groups by its first line,
//! so no report is dropped.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::dropbox::{Entry, Kind};

/// How many frames a signature keeps.
const TOP_FRAMES: usize = 3;

/// Java and Kotlin frames from the platform and its libraries; a signature prefers the app's own.
const FRAMEWORK: &[&str] = &[
    "java.",
    "javax.",
    "jdk.",
    "sun.",
    "libcore.",
    "dalvik.",
    "android.",
    "androidx.",
    "com.android.",
    "com.google.android.",
    "kotlin.",
    "kotlinx.",
    "org.jetbrains.",
];

/// An iOS crash report (`.ips`), kept as the text the device wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IosCrash {
    /// When it was captured (`YYYY-MM-DD HH:MM:SS`), empty when the report doesn't say.
    pub time: String,
    pub process: Option<String>,
    pub text: String,
}

impl IosCrash {
    /// Reads an `.ips` file: a JSON header line, then the report's JSON (a legacy file is the
    /// report alone). Text that isn't either is kept whole and groups by its first line.
    pub fn parse(text: &str) -> IosCrash {
        let body = body(text);
        let header = text.lines().next().and_then(|l| serde_json::from_str::<Value>(l).ok());
        let at = |v: &Option<Value>, key: &str| v.as_ref().and_then(|v| v.get(key)).and_then(Value::as_str).map(str::to_owned);
        let time = at(&body, "captureTime").or_else(|| at(&header, "timestamp")).unwrap_or_default();
        let process = at(&body, "procName").or_else(|| at(&header, "app_name"));
        IosCrash { time: time.chars().take(19).collect(), process, text: text.to_owned() }
    }
}

/// The report's JSON: the text after the header line, else the whole text.
pub(crate) fn body(text: &str) -> Option<Value> {
    let rest = text.split_once('\n').map(|(_, r)| r);
    rest.and_then(|r| serde_json::from_str(r).ok()).or_else(|| serde_json::from_str(text).ok())
}

/// One failure report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Report {
    Android(Entry),
    Ios(IosCrash),
}

impl Report {
    /// When it happened, as the device printed it (`YYYY-MM-DD HH:MM:SS...`).
    pub fn time(&self) -> &str {
        match self {
            Report::Android(e) => &e.time,
            Report::Ios(c) => &c.time,
        }
    }

    fn text(&self) -> &str {
        match self {
            Report::Android(e) => &e.text,
            Report::Ios(c) => &c.text,
        }
    }
}

/// A report and the device it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub device: String,
    pub report: Report,
}

/// Failures with one signature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub signature: String,
    /// A short stable id of the signature (12 hex digits).
    pub id: String,
    pub count: usize,
    /// The devices that hit it, sorted, once each.
    pub devices: Vec<String>,
    pub first: String,
    pub last: String,
    /// The newest failure of the group.
    pub representative: Failure,
}

/// The signature of one report: `<kind>|<what>|<frame>;<frame>;<frame>`.
pub fn signature(report: &Report) -> String {
    let parsed = match report {
        Report::Android(e) => match e.kind {
            Kind::Crash => java_crash(&e.text, e.process.as_deref()),
            Kind::Anr => anr(&e.text, e.process.as_deref()),
            Kind::Native => tombstone(&e.text, e.process.as_deref()),
        },
        Report::Ios(c) => ios(&c.text, c.process.as_deref()),
    };
    parsed.unwrap_or_else(|| format!("raw|{}", normalize_line(first_line(report))))
}

/// The line a report with no readable stack groups by: an Android entry's first line after its
/// `Key: value` headers, else the text's first line.
fn first_line(report: &Report) -> &str {
    let text = report.text();
    let from = match report {
        Report::Android(_) => text.split_once("\n\n").map_or(text, |(_, rest)| rest),
        Report::Ios(_) => text,
    };
    from.lines().find(|l| !l.trim().is_empty()).unwrap_or("")
}

/// Groups `failures` by signature, most frequent first, then most recent.
pub fn group(failures: &[Failure]) -> Vec<Group> {
    let mut groups: Vec<(Group, BTreeSet<String>)> = Vec::new();
    for f in failures {
        let sig = signature(&f.report);
        let time = f.report.time();
        match groups.iter_mut().find(|(g, _)| g.signature == sig) {
            Some((g, devices)) => {
                g.count += 1;
                devices.insert(f.device.clone());
                if time < g.first.as_str() {
                    g.first = time.to_owned();
                }
                if time >= g.last.as_str() {
                    g.last = time.to_owned();
                    g.representative = f.clone();
                }
            }
            None => {
                let id = Sha256::digest(sig.as_bytes()).iter().take(6).map(|b| format!("{b:02x}")).collect();
                let group = Group {
                    signature: sig,
                    id,
                    count: 1,
                    devices: Vec::new(),
                    first: time.to_owned(),
                    last: time.to_owned(),
                    representative: f.clone(),
                };
                groups.push((group, BTreeSet::from([f.device.clone()])));
            }
        }
    }
    let mut out: Vec<Group> = groups
        .into_iter()
        .map(|(mut g, devices)| {
            g.devices = devices.into_iter().collect();
            g
        })
        .collect();
    out.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| b.last.cmp(&a.last)));
    out
}

fn join(kind: &str, what: &str, frames: &[String]) -> String {
    format!("{kind}|{what}|{}", frames.join(";"))
}

/// Up to [`TOP_FRAMES`] frames, the in-app ones when there are any; else the platform's after the
/// process they ran in, which nothing else in the signature tells apart from another app's.
fn top(frames: Vec<(String, bool)>, process: Option<&str>) -> Vec<String> {
    let app: Vec<String> = frames.iter().filter(|(_, app)| *app).map(|(f, _)| f.clone()).collect();
    if !app.is_empty() {
        return app.into_iter().take(TOP_FRAMES).collect();
    }
    process.map(str::to_owned).into_iter().chain(frames.into_iter().map(|(f, _)| f).take(TOP_FRAMES)).collect()
}

/// Whether an iOS image is the platform's: a system path, or one in a simulator's runtime, which a
/// report writes as `/Volumes/VOLUME/*/CoreFoundation.framework/…` (an app's own there, such as
/// Maps', is under its `.app`).
fn ios_platform(path: &str) -> bool {
    let system = ["/System/", "/usr/lib/", "/usr/libexec/"].iter().any(|p| path.starts_with(p));
    system || ((path.starts_with("/Volumes/VOLUME/") || path.contains("/RuntimeRoot/")) && !path.contains(".app/"))
}

/// `at pkg.Class.method(File.kt:12)` lines, as normalized frames.
fn java_frames<'a>(lines: impl Iterator<Item = &'a str>) -> Vec<(String, bool)> {
    lines
        .filter_map(|l| l.trim().strip_prefix("at "))
        .map(|f| {
            let name = f.split('(').next().unwrap_or(f);
            let app = !FRAMEWORK.iter().any(|p| name.starts_with(p));
            (normalize_frame(&format!("{name}({})", file_of(f))), app)
        })
        .collect()
}

/// The source file in `Class.method(File.kt:12)`, without its line number.
fn file_of(frame: &str) -> &str {
    let inner = frame.split_once('(').map_or("", |(_, r)| r.trim_end_matches(')'));
    inner.split(':').next().unwrap_or("")
}

fn java_crash(text: &str, process: Option<&str>) -> Option<String> {
    let mut lines = text.lines().skip_while(|l| !l.trim().is_empty()).skip_while(|l| l.trim().is_empty());
    let first = lines.next()?.trim();
    let kind = first.split(':').next()?.trim();
    // An exception type is a dotted or `$`-nested class name, nothing else.
    if kind.is_empty() || !kind.chars().all(|c| c.is_alphanumeric() || matches!(c, '.' | '$' | '_')) {
        return None;
    }
    let frames = java_frames(lines.take_while(|l| !l.trim_start().starts_with("Caused by:")));
    if frames.is_empty() {
        return None;
    }
    Some(join("crash", kind, &top(frames, process)))
}

fn anr(text: &str, process: Option<&str>) -> Option<String> {
    let mut lines = text.lines();
    lines.find(|l| l.starts_with("\"main\" "))?;
    let frames = java_frames(lines.take_while(|l| !l.trim().is_empty()));
    if frames.is_empty() {
        return None;
    }
    Some(join("anr", "main", &top(frames, process)))
}

fn tombstone(text: &str, process: Option<&str>) -> Option<String> {
    let signal = text.lines().find_map(|l| l.trim().strip_prefix("signal "))?;
    // `11 (SIGSEGV), code 1 (SEGV_MAPERR), fault addr 0x0`: the names, never the numbers.
    let names: Vec<&str> = signal.split('(').skip(1).filter_map(|p| p.split(')').next()).take(2).collect();
    let mut lines = text.lines().skip_while(|l| l.trim() != "backtrace:");
    lines.next()?;
    let frames: Vec<(String, bool)> = lines
        .map(str::trim)
        .take_while(|l| l.starts_with('#'))
        .map(|l| {
            let mut words = l.split_whitespace().skip(3); // `#00 pc <offset>`
            let lib = words.next().unwrap_or("");
            let symbol = native_symbol(l);
            let base = lib.rsplit('/').next().unwrap_or(lib);
            let app = !["/system/", "/apex/", "/vendor/", "/product/", "/system_ext/"].iter().any(|p| lib.starts_with(p));
            (
                normalize_frame(&match symbol {
                    Some(s) if !lib.is_empty() => format!("{base}!{s}"),
                    _ => base.to_owned(),
                }),
                app,
            )
        })
        .collect();
    if frames.is_empty() {
        return None;
    }
    Some(join("native", &names.join("/"), &top(frames, process)))
}

/// A native frame's symbol: the first parenthesized group after the library path that isn't a
/// `(BuildId: ...)` or `(offset 0x...)`, without its `+NNN`.
fn native_symbol(frame: &str) -> Option<&str> {
    let groups = frame.split(" (").skip(1).filter_map(|g| g.split(')').next());
    let symbol = groups.into_iter().find(|g| !g.starts_with("BuildId") && !g.starts_with("offset"))?;
    Some(symbol.split('+').next().unwrap_or(symbol)).filter(|s| !s.is_empty())
}

fn ios(text: &str, process: Option<&str>) -> Option<String> {
    let v = body(text)?;
    let exception = v.get("exception")?;
    let what: Vec<&str> = ["type", "signal"].iter().filter_map(|k| exception.get(k).and_then(Value::as_str)).collect();
    let images = v.get("usedImages").and_then(Value::as_array);
    let threads = v.get("threads")?.as_array()?;
    let thread = threads.iter().find(|t| t.get("triggered").and_then(Value::as_bool) == Some(true)).or_else(|| {
        let index = v.get("faultingThread")?.as_u64()?;
        threads.get(index as usize)
    })?;
    let frames: Vec<(String, bool)> = thread
        .get("frames")?
        .as_array()?
        .iter()
        .map(|f| {
            let image = f.get("imageIndex").and_then(Value::as_u64).and_then(|i| images?.get(i as usize));
            let path = image.and_then(|i| i.get("path")).and_then(Value::as_str).unwrap_or("");
            let name = image.and_then(|i| i.get("name")).and_then(Value::as_str).unwrap_or("?");
            let app = !ios_platform(path);
            let label = match f.get("symbol").and_then(Value::as_str) {
                Some(s) => format!("{name}!{s}"),
                None => name.to_owned(),
            };
            (normalize_frame(&label), app)
        })
        .collect();
    if frames.is_empty() {
        return None;
    }
    Some(join("ios", &what.join("/"), &top(frames, process)))
}

static HEX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"0x[0-9a-fA-F]+|@[0-9a-fA-F]{4,}").expect("a valid regex"));
static LAMBDA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(ExternalSyntheticLambda|[$#])\d+").expect("a valid regex"));
static DIGITS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+").expect("a valid regex"));

/// A frame without what changes between builds and runs: hex addresses and ids, lambda and
/// closure indices (`lambda$run$3`, `$$ExternalSyntheticLambda12`, `closure #2`).
fn normalize_frame(frame: &str) -> String {
    let s = HEX.replace_all(frame, "0x");
    let s = LAMBDA.replace_all(&s, "${1}N");
    s.into_owned()
}

/// A line without its numbers, for reports with no stack to read.
pub fn normalize_line(line: &str) -> String {
    let s = HEX.replace_all(line.trim(), "ADDR");
    DIGITS.replace_all(&s, "#").into_owned()
}

#[cfg(test)]
mod tests;
