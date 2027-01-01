//! How the desktop's DevTools host (#3862) hands its panels' snapshots to the API: one private
//! file, `<state dir>/devtools/host.json`, the host rewrites a moment after a panel's data
//! changes and every few seconds besides, and the `devtools` method reads. The desktop is a
//! different process from the API server, so the file is the link, as `highlight_store`'s is.
//!
//! The file says which process wrote it and when; a file nobody has refreshed for [`FRESH_MS`]
//! is a host that has closed, and the read says so rather than serving old data.

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Map, Value, json};

use crate::devtools::{self, Console, Event, Filter, Level, MAX_EVENTS, Ring};
use crate::devtools_actions::{ActionEntry, MAX_ENTRIES};
use sim_core::hostfs::OpenOptionsExt as _;

/// The file the host publishes.
pub const FILE: &str = "host.json";

/// How long a published file counts as a running host.
pub const FRESH_MS: u64 = 15_000;

/// The folder under the state directory.
pub fn dir_in(state_dir: &Path) -> PathBuf {
    state_dir.join("devtools")
}

/// Writes the host's file: its process, the time and each panel's snapshot. A private file
/// renamed over the old one, so a reader never sees half of it.
pub fn publish(dir: &Path, pid: u32, now_ms: u64, panels: &[(&str, Value)]) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut map = Map::new();
    for (id, snapshot) in panels {
        map.insert((*id).to_owned(), snapshot.clone());
    }
    let body = serde_json::to_vec(&json!({"version": devtools::SNAPSHOT_VERSION, "pid": pid, "updated_ms": now_ms, "panels": map}))
        .map_err(|e| e.to_string())?;
    static WRITES: AtomicU64 = AtomicU64::new(0);
    let tmp = dir.join(format!(".{FILE}.{pid}.{}.tmp", WRITES.fetch_add(1, Ordering::Relaxed)));
    let mut f =
        OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    f.write_all(&body).map_err(|e| format!("{}: {e}", tmp.display()))?;
    drop(f);
    std::fs::rename(&tmp, dir.join(FILE)).map_err(|e| format!("{}: {e}", dir.display()))
}

/// What a read of the host's file found.
#[derive(Clone, Debug, PartialEq)]
pub struct Host {
    pub pid: u64,
    pub age_ms: u64,
    pub panels: Map<String, Value>,
}

/// Reads the host's file at `now_ms`. No file, a stale one or one that isn't the host's format
/// is an `Err` that says what to do.
pub fn read(dir: &Path, now_ms: u64) -> Result<Host, String> {
    let path = dir.join(FILE);
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(unavailable()),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let v: Value = serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    let (Some(pid), Some(updated), Some(panels)) = (v["pid"].as_u64(), v["updated_ms"].as_u64(), v["panels"].as_object()) else {
        return Err(format!("{}: not a DevTools host file", path.display()));
    };
    let age_ms = now_ms.saturating_sub(updated);
    if age_ms > FRESH_MS {
        return Err(format!("the DevTools host (pid {pid}) last published {}s ago: it is closed or hung. {}", age_ms / 1000, start_hint()));
    }
    Ok(Host { pid, age_ms, panels: panels.clone() })
}

fn start_hint() -> &'static str {
    "Start the desktop from a build with the `devtools` feature (`cargo run -p simee-desktop --features devtools`, from desktop/)"
}

/// The answer for a machine with no host: a release build has none by design.
pub fn unavailable() -> String {
    format!("no DevTools host is running: release builds of the desktop don't contain it. {}", start_hint())
}

/// What a `devtools` call asks of the Console's snapshot.
#[derive(Clone, Debug, Default)]
pub struct ConsoleQuery {
    /// Show this level and worse.
    pub level: Option<Level>,
    pub target: Option<String>,
    pub find: Option<String>,
    pub regex: bool,
    pub case: bool,
    /// The newest events to return (default 200, at most [`MAX_EVENTS`]).
    pub limit: Option<usize>,
}

/// The published Console snapshot with the query's filter applied: the events are read back from
/// the file (already redacted when they entered the ring) and cut to the newest `limit`.
pub fn console_view(snapshot: &Value, q: &ConsoleQuery) -> Result<Value, String> {
    let events: Vec<Event> = serde_json::from_value(snapshot["events"].clone()).map_err(|e| format!("console snapshot: {e}"))?;
    let mut console = Console::default();
    if let Some(level) = q.level {
        console.filter.set_min_level(level);
    }
    console.filter.target = q.target.clone().unwrap_or_default();
    let filter: &mut Filter = &mut console.filter;
    filter.set_find(q.find.as_deref().unwrap_or(""), q.regex, q.case);
    if let Some(e) = filter.error() {
        return Err(format!("find: {e}"));
    }
    let shown: Vec<&Event> = events.iter().filter(|e| filter.matches(e)).collect();
    let limit = q.limit.unwrap_or(200).clamp(1, MAX_EVENTS);
    let from = shown.len().saturating_sub(limit);
    let mut out = snapshot.clone();
    out["filter"] = filter.to_json();
    out["shown"] = shown.len().into();
    out["events"] = serde_json::to_value(&shown[from..]).map_err(|e| e.to_string())?;
    Ok(out)
}

/// The published Actions snapshot cut to what the query asks: only the actions whose name or
/// summary contains `find` (plain text, any case), and the newest `limit` of them.
pub fn actions_view(snapshot: &Value, q: &ConsoleQuery) -> Result<Value, String> {
    let all: Vec<ActionEntry> = serde_json::from_value(snapshot["actions"].clone()).map_err(|e| format!("actions snapshot: {e}"))?;
    let needle = q.find.as_deref().unwrap_or("").to_lowercase();
    let shown: Vec<&ActionEntry> = all
        .iter()
        .filter(|a| needle.is_empty() || a.name.to_lowercase().contains(&needle) || a.summary.to_lowercase().contains(&needle))
        .collect();
    let limit = q.limit.unwrap_or(200).clamp(1, MAX_ENTRIES);
    let from = shown.len().saturating_sub(limit);
    let mut out = snapshot.clone();
    out["shown"] = shown.len().into();
    out["actions"] = serde_json::to_value(&shown[from..]).map_err(|e| e.to_string())?;
    Ok(out)
}

/// What the host publishes for the Console: the whole ring's newest events, unfiltered.
pub fn console_snapshot(ring: &Ring) -> Value {
    Console::default().snapshot(ring, MAX_EVENTS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("simee-devtools-store-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn ring() -> Ring {
        let mut r = Ring::default();
        r.push(1, Level::Debug, "a", "quiet", &[]);
        r.push(2, Level::Error, "b", "loud one", &[]);
        r.push(3, Level::Error, "b", "loud two", &[]);
        r
    }

    #[test]
    fn publishes_and_reads_back_while_fresh() {
        let d = dir("fresh");
        publish(&d, 42, 1_000, &[("console", console_snapshot(&ring()))]).expect("publish");
        let host = read(&d, 3_000).expect("read");
        assert_eq!((host.pid, host.age_ms), (42, 2_000));
        assert_eq!(host.panels["console"]["panel"], "console");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(d.join(FILE)).expect("meta").permissions().mode();
            assert_eq!(mode & 0o077, 0, "a private file");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn no_file_and_a_stale_one_answer_clearly() {
        let d = dir("none");
        let e = read(&d, 0).expect_err("an error");
        assert!(e.contains("no DevTools host is running") && e.contains("release builds"), "{e}");
        publish(&d, 7, 1_000, &[]).expect("publish");
        let e = read(&d, 1_000 + FRESH_MS + 5_000).expect_err("an error");
        assert!(e.contains("pid 7") && e.contains("20s ago"), "{e}");
        std::fs::write(d.join(FILE), b"{}").expect("write");
        assert!(read(&d, 0).expect_err("an error").contains("not a DevTools host file"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_actions_view_filters_by_text_and_limits() {
        let mut log = crate::devtools_actions::ActionLog::default();
        log.record(1, "Select(\"A1\")", 10, Some(true), false);
        log.record(2, "Refresh", 20, Some(false), false);
        log.record(3, "Select(\"B2\")", 30, Some(true), false);
        let snap = log.snapshot(500);
        let all = actions_view(&snap, &ConsoleQuery::default()).expect("view");
        assert_eq!((all["shown"].as_u64(), all["panel"].as_str()), (Some(3), Some("actions")));
        let sel = actions_view(&snap, &ConsoleQuery { find: Some("SELECT".into()), limit: Some(1), ..Default::default() }).expect("view");
        assert_eq!((sel["shown"].as_u64(), sel["actions"].as_array().map(Vec::len)), (Some(2), Some(1)));
        assert_eq!(sel["actions"][0]["seq"], 2);
        assert!(actions_view(&serde_json::json!({}), &ConsoleQuery::default()).is_err());
    }

    #[test]
    fn the_console_view_filters_and_limits() {
        let snap = console_snapshot(&ring());
        let all = console_view(&snap, &ConsoleQuery::default()).expect("view");
        assert_eq!(all["shown"], 3);
        let errors = console_view(&snap, &ConsoleQuery { level: Some(Level::Error), limit: Some(1), ..Default::default() }).expect("view");
        assert_eq!((errors["shown"].as_u64(), errors["events"].as_array().map(Vec::len)), (Some(2), Some(1)));
        assert_eq!(errors["events"][0]["message"], "loud two");
        let found = console_view(&snap, &ConsoleQuery { find: Some("LOUD o".into()), ..Default::default() }).expect("view");
        assert_eq!(found["shown"], 1);
        let bad = console_view(&snap, &ConsoleQuery { find: Some("(".into()), regex: true, ..Default::default() });
        assert!(bad.expect_err("an error").starts_with("find: "));
    }
}
