//! `logs`' buffers, `since`, `clear` and `regex` (#2477): which of Android's log buffers a read
//! takes (`main`, `system`, `crash`, `events`, `radio`), where it starts (a Unix time in ms, the
//! session start a client recorded), the pattern its lines must match, and how simee's guest
//! agent's log entries (read from logd's `logdr` socket, `native/SimeeSettings.java`) become the
//! same `threadtime` lines stock `logcat -v threadtime` prints, so the two paths answer alike.

use regex::{Regex, RegexBuilder};
use serde_json::Value;

/// One of logd's log buffers a `logs` call can read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Buffer {
    Main,
    Radio,
    Events,
    System,
    Crash,
}

impl Buffer {
    /// Every buffer `logs` reads, in logd's id order.
    pub const ALL: [Buffer; 5] = [Buffer::Main, Buffer::Radio, Buffer::Events, Buffer::System, Buffer::Crash];
    /// What `logcat` reads when no `-b` is given.
    pub const DEFAULT: [Buffer; 3] = [Buffer::Main, Buffer::System, Buffer::Crash];

    /// The name `logcat -b` takes.
    pub fn name(self) -> &'static str {
        match self {
            Buffer::Main => "main",
            Buffer::Radio => "radio",
            Buffer::Events => "events",
            Buffer::System => "system",
            Buffer::Crash => "crash",
        }
    }

    /// logd's log id (`log_id_t`), what its `lids=` takes.
    pub fn lid(self) -> u32 {
        match self {
            Buffer::Main => 0,
            Buffer::Radio => 1,
            Buffer::Events => 2,
            Buffer::System => 3,
            Buffer::Crash => 4,
        }
    }

    fn named(name: &str) -> Option<Buffer> {
        Buffer::ALL.into_iter().find(|b| b.name() == name)
    }
}

/// `buffer`: one name, a comma-separated list, `default` (logcat's own: main, system, crash) or
/// `all`; `None` when absent. Each buffer once, in logd's id order.
pub fn parse_buffers(p: &Value) -> Result<Option<Vec<Buffer>>, String> {
    let text = match p.get("buffer") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(s)) => s.as_str(),
        Some(_) => return Err("buffer must be a string: main, system, crash, events, radio (comma-separated), default or all".into()),
    };
    let mut out = Vec::new();
    for word in text.split(',').map(str::trim) {
        let more: Vec<Buffer> = match word.to_ascii_lowercase().as_str() {
            "all" => Buffer::ALL.to_vec(),
            "default" => Buffer::DEFAULT.to_vec(),
            name => vec![Buffer::named(name).ok_or_else(|| {
                format!("buffer must name main, system, crash, events or radio (comma-separated), default or all, not `{word}`")
            })?],
        };
        out.extend(more);
    }
    let mut sorted: Vec<Buffer> = Buffer::ALL.into_iter().filter(|b| out.contains(b)).collect();
    sorted.dedup();
    Ok(Some(sorted))
}

/// `since`: a Unix time in milliseconds (the session start a client recorded), `None` when absent.
pub fn parse_since(p: &Value) -> Result<Option<i64>, String> {
    match p.get("since") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_i64()
            .filter(|ms| *ms >= 0)
            .map(Some)
            .ok_or_else(|| format!("since must be a Unix time in milliseconds (a whole number, 0 or more), not {v}")),
    }
}

/// The longest compiled `regex` accepted: a hostile pattern can't stall the server.
const REGEX_LIMIT: usize = 1 << 20;

/// A `regex` a kept line matches somewhere.
#[derive(Clone, Debug)]
pub struct LinePattern(Regex);

impl LinePattern {
    pub fn is_match(&self, line: &str) -> bool {
        self.0.is_match(line)
    }
}

/// `regex`: the pattern a line must match somewhere to be kept, `None` when absent.
pub fn parse_regex(p: &Value) -> Result<Option<LinePattern>, String> {
    let text = match p.get("regex") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(s)) => s,
        Some(_) => return Err("regex must be a string".into()),
    };
    RegexBuilder::new(text).size_limit(REGEX_LIMIT).build().map(|re| Some(LinePattern(re))).map_err(|e| match e {
        regex::Error::CompiledTooBig(_) => "regex is too large".to_owned(),
        e => format!("regex isn't a pattern: {}", e.to_string().lines().last().unwrap_or("").trim_start_matches("error: ")),
    })
}

/// The lines `re` matches (all of them without one).
pub fn matching(lines: Vec<String>, re: Option<&LinePattern>) -> Vec<String> {
    match re {
        Some(re) => lines.into_iter().filter(|l| re.is_match(l)).collect(),
        None => lines,
    }
}

/// An iOS `log` column header: `Timestamp  Ty Process[PID:TID]`, which `log show` and `log stream`
/// print before the first line.
pub fn is_log_header(line: &str) -> bool {
    let line = line.trim_end();
    line.starts_with("Timestamp") && line.ends_with("Process[PID:TID]")
}

/// `lines` without `log`'s column header (it is not a log line). Only the leading lines are
/// checked: a header is printed before the first entry, after an optional "Filtering ..." note.
pub fn without_log_header(lines: Vec<String>) -> Vec<String> {
    match lines.iter().take(3).position(|l| is_log_header(l)) {
        Some(i) => lines.into_iter().enumerate().filter(|(n, _)| *n != i).map(|(_, l)| l).collect(),
        None => lines,
    }
}

/// `logcat -t`'s and logd's `start=` time for a Unix time in ms: `<seconds>.<milliseconds>`.
pub fn logcat_time(ms: i64) -> String {
    format!("{}.{:03}", ms.div_euclid(1000), ms.rem_euclid(1000))
}

/// iOS `log show --start`'s time for a Unix time in ms: `YYYY-MM-DD HH:MM:SS+0000` (UTC, to the
/// second; `log` takes no fraction).
pub fn log_show_start(ms: i64) -> String {
    let (y, mo, d, h, mi, s) = civil(ms.div_euclid(1000));
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}+0000")
}

/// A Unix time as local time in RFC 3339, `2026-12-18T14:48:15-06:00`, for a zone `offset_s` east
/// of UTC (#4208).
pub fn rfc3339_at(epoch_s: i64, offset_s: i64) -> String {
    let (y, mo, d, h, mi, s) = civil(epoch_s + offset_s);
    let sign = if offset_s < 0 { '-' } else { '+' };
    let abs = offset_s.abs();
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}{sign}{:02}:{:02}", abs / 3600, abs % 3600 / 60)
}

/// A Unix time in seconds as (year, month, day, hour, minute, second), UTC.
fn civil(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Howard Hinnant's days_from_civil, inverted.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d, (rem / 3600) as u32, (rem % 3600 / 60) as u32, (rem % 60) as u32)
}

/// One log entry as the guest agent reads it from logd: its realtime stamp, the guest's UTC offset
/// at that time (what logcat's `localtime` applies), who logged it, its priority letter, tag and
/// message (an events entry's tag name and its values already printed as logcat prints them).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub sec: i64,
    pub nsec: u32,
    pub utc_offset_s: i64,
    pub pid: i32,
    pub tid: i32,
    pub uid: Option<u32>,
    pub priority: char,
    pub tag: String,
    pub message: String,
}

impl Entry {
    /// An entry of the agent's reply: `[sec, nsec, utc_offset_s, pid, tid, uid|null, "P", tag, message]`.
    pub fn from_agent(v: &Value) -> Option<Entry> {
        let a = v.as_array().filter(|a| a.len() == 9)?;
        let int = |i: usize| a[i].as_i64();
        Some(Entry {
            sec: int(0)?,
            nsec: u32::try_from(int(1)?).ok()?,
            utc_offset_s: int(2)?,
            pid: i32::try_from(int(3)?).ok()?,
            tid: i32::try_from(int(4)?).ok()?,
            uid: a[5].as_u64().and_then(|u| u32::try_from(u).ok()),
            priority: a[6].as_str()?.chars().next()?,
            tag: a[7].as_str()?.to_owned(),
            message: a[8].as_str()?.to_owned(),
        })
    }

    /// The entry as `logcat -v threadtime` prints it: `MM-DD HH:MM:SS.mmm  pid  tid P tag     : message`,
    /// one line per line of the message (logcat repeats the prefix), a trailing newline dropped.
    pub fn threadtime(&self) -> Vec<String> {
        let (_, mo, d, h, mi, s) = civil(self.sec + self.utc_offset_s);
        let prefix = format!(
            "{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}.{:03} {:5} {:5} {} {:<8}: ",
            self.nsec / 1_000_000,
            self.pid,
            self.tid,
            self.priority,
            self.tag
        );
        let message = self.message.trim_end_matches('\n');
        message.split('\n').map(|line| format!("{prefix}{line}")).collect()
    }
}

/// The agent's `logs` reply's entries as `threadtime` lines, oldest first, kept to the app's uid
/// (the reply's `uid`, the package it was asked for) when there is one, as `logcat --uid` keeps them.
pub fn agent_lines(reply: &Value) -> Result<Vec<String>, String> {
    let uid = reply.get("uid").and_then(Value::as_u64).and_then(|u| u32::try_from(u).ok());
    let entries = reply.get("entries").and_then(Value::as_array).ok_or("the agent's logs reply has no entries")?;
    let mut out = Vec::new();
    for v in entries {
        let e = Entry::from_agent(v).ok_or_else(|| format!("the agent's log entry is malformed: {v}"))?;
        if uid.is_none_or(|u| e.uid == Some(u)) {
            out.extend(e.threadtime());
        }
    }
    Ok(out)
}

/// The agent's `logs` request: the buffers by logd id, where it starts (an absolute Unix time in
/// ms, or a window back from the guest's own clock), the app whose lines are kept, and whether the
/// buffers are cleared instead.
pub fn agent_request(buffers: &[Buffer], since_ms: Option<i64>, last_ms: u64, package: Option<&str>, clear: bool) -> Value {
    let lids: Vec<u32> = buffers.iter().map(|b| b.lid()).collect();
    serde_json::json!({
        "op": "logs",
        "lids": lids,
        "start_ms": since_ms,
        "last_ms": if since_ms.is_some() { None } else { Some(last_ms) },
        "package": package,
        "clear": clear,
    })
}

/// The `logcat` arguments of a stock read: the buffers and where it starts (a `-t` time).
pub fn logcat_buffer_args(buffers: &[Buffer]) -> Vec<String> {
    buffers.iter().flat_map(|b| ["-b".to_owned(), b.name().to_owned()]).collect()
}

/// The names of `buffers`, for a result.
pub fn names(buffers: &[Buffer]) -> Vec<&'static str> {
    buffers.iter().map(|b| b.name()).collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_log_column_header_is_dropped_from_the_leading_lines_only() {
        let h = "Timestamp               Ty Process[PID:TID]";
        let v = |l: &[&str]| l.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(super::without_log_header(v(&[h, "a", "b"])), v(&["a", "b"]));
        assert_eq!(
            super::without_log_header(v(&["Filtering the log output using: x", h, "a"])),
            v(&["Filtering the log output using: x", "a"])
        );
        assert_eq!(super::without_log_header(v(&["a", "b", "c", h])), v(&["a", "b", "c", h]), "a later line is a log line");
        assert_eq!(super::without_log_header(v(&["Timestamp of x", "a"])), v(&["Timestamp of x", "a"]));
        assert!(super::without_log_header(Vec::new()).is_empty());
    }

    use super::*;
    use serde_json::json;

    #[test]
    fn rfc3339_at_prints_local_time_with_the_zone() {
        assert_eq!(rfc3339_at(1_797_653_295, -21_600), "2026-12-18T22:08:15-06:00");
        assert_eq!(rfc3339_at(0, 0), "1970-01-01T00:00:00+00:00");
        assert_eq!(rfc3339_at(1_797_653_295, 19_800), "2026-12-19T09:38:15+05:30");
    }

    #[test]
    fn buffers_read_names_lists_and_the_shorthands() {
        assert_eq!(parse_buffers(&json!({})), Ok(None));
        assert_eq!(parse_buffers(&json!({"buffer": "crash"})), Ok(Some(vec![Buffer::Crash])));
        assert_eq!(parse_buffers(&json!({"buffer": "crash, Main,crash"})), Ok(Some(vec![Buffer::Main, Buffer::Crash])));
        assert_eq!(parse_buffers(&json!({"buffer": "default"})), Ok(Some(Buffer::DEFAULT.to_vec())));
        assert_eq!(parse_buffers(&json!({"buffer": "all"})), Ok(Some(Buffer::ALL.to_vec())));
        assert!(parse_buffers(&json!({"buffer": "kernel"})).expect_err("unknown").contains("`kernel`"));
        assert!(parse_buffers(&json!({"buffer": ["main"]})).is_err());
        assert_eq!(names(&Buffer::DEFAULT), ["main", "system", "crash"]);
        assert_eq!(Buffer::ALL.map(Buffer::lid), [0, 1, 2, 3, 4]);
    }

    #[test]
    fn since_is_unix_ms() {
        assert_eq!(parse_since(&json!({})), Ok(None));
        assert_eq!(parse_since(&json!({"since": 1_765_270_800_123_i64})), Ok(Some(1_765_270_800_123)));
        assert!(parse_since(&json!({"since": -1})).is_err());
        assert!(parse_since(&json!({"since": "yesterday"})).is_err());
        assert!(parse_since(&json!({"since": 1.5})).is_err());
        assert_eq!(logcat_time(1_765_270_800_045), "1765270800.045");
        assert_eq!(log_show_start(1_765_270_800_999), "2025-12-09 09:00:00+0000");
        assert_eq!(log_show_start(0), "1970-01-01 00:00:00+0000");
        assert_eq!(log_show_start(951_825_600_000), "2000-02-29 12:00:00+0000", "a leap day");
    }

    #[test]
    fn regex_keeps_the_lines_it_matches() {
        assert!(parse_regex(&json!({})).expect("none").is_none());
        let re = parse_regex(&json!({"regex": "Fatal|ANR in"})).expect("ok").expect("some");
        let lines = vec!["a FATAL".to_owned(), "x Fatal exception".to_owned(), "ANR in com.x".to_owned()];
        assert_eq!(matching(lines.clone(), Some(&re)), ["x Fatal exception", "ANR in com.x"]);
        assert_eq!(matching(lines.clone(), None), lines);
        assert!(parse_regex(&json!({"regex": "("})).expect_err("bad").starts_with("regex isn't a pattern"));
        assert!(parse_regex(&json!({"regex": 3})).is_err());
        assert_eq!(parse_regex(&json!({"regex": "a{1000}{1000}"})).expect_err("big"), "regex is too large");
    }

    #[test]
    fn an_entry_prints_as_logcat_threadtime() {
        let e = Entry {
            sec: 1_765_270_800,
            nsec: 45_600_000,
            utc_offset_s: -8 * 3600,
            pid: 642,
            tid: 680,
            uid: Some(1000),
            priority: 'I',
            tag: "AM".into(),
            message: "one\ntwo\n".into(),
        };
        assert_eq!(e.threadtime(), ["12-09 01:00:00.045   642   680 I AM      : one", "12-09 01:00:00.045   642   680 I AM      : two"]);
        // What logcat_tail's parser reads back.
        assert_eq!(crate::logcat::parse_line(&e.threadtime()[0]), Some(('I', "AM", "one")));
        let long = Entry { tag: "ActivityManager".into(), message: String::new(), pid: 123_456, ..e };
        assert_eq!(long.threadtime(), ["12-09 01:00:00.045 123456   680 I ActivityManager: "]);
    }

    #[test]
    fn the_agents_reply_reads_into_lines_kept_to_an_uid() {
        let reply = json!({"ok": true, "entries": [
            [1_765_270_800, 0, 0, 10, 11, 10_050, "E", "App", "boom"],
            [1_765_270_801, 0, 0, 12, 12, null, "I", "am_proc_start", "[0,12,10050,com.x]"],
        ]});
        assert_eq!(agent_lines(&reply).expect("lines").len(), 2);
        let mut app = reply.clone();
        app["uid"] = json!(10_050);
        assert_eq!(agent_lines(&app).expect("lines"), ["12-09 09:00:00.000    10    11 E App     : boom"]);
        assert!(agent_lines(&json!({"entries": [[1]]})).is_err());
        assert!(agent_lines(&json!({})).is_err());
    }

    #[test]
    fn the_agent_request_names_lids_and_a_start() {
        let req = agent_request(&[Buffer::Main, Buffer::Crash], Some(5), 60_000, Some("com.x"), false);
        assert_eq!(req, json!({"op": "logs", "lids": [0, 4], "start_ms": 5, "last_ms": null, "package": "com.x", "clear": false}));
        let req = agent_request(&[Buffer::Events], None, 60_000, None, true);
        assert_eq!(req["last_ms"], 60_000);
        assert_eq!(logcat_buffer_args(&[Buffer::Main, Buffer::Events]), ["-b", "main", "-b", "events"]);
    }
}
