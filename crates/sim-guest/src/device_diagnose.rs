//! `device_diagnose` (#6422): what is wrong with one iOS simulator, from facts its caller reads: its runtime and
//! whether that is still mounted, how far its boot got, which of its daemons keep crashing, and the host's state.
//! [`findings`] is pure, in `doctor`'s shape with the evidence beside it; it never changes a device, and a fix is a
//! command or a method for somebody to run.
//!
//! [`KNOWN`] is the list of problems of a runtime that were reproduced on a simee host: an entry says how.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{Value, json};

use sim_core::doctor::{Fix, Level};

/// How far back the device's log is read for daemons that ended.
pub const WINDOW_S: u64 = 300;
/// A daemon that crashed this often in the window keeps crashing: launchd starts one again at most every 10 s,
/// and one or two crashes are an accident.
pub const LOOP: usize = 3;
/// A boot that is at one stage for this long isn't moving: a first boot's longest stage, its data migration, ends
/// within this on a busy host (`boot`'s own default deadline is this long for the whole boot).
pub const STALLED_S: u64 = 180;

/// One finding.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Finding {
    pub id: &'static str,
    pub status: Level,
    pub finding: String,
    /// What was read, as data.
    pub evidence: Value,
    pub fix: Option<Fix>,
}

/// A daemon of the device that crashed, as its launchd logged it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Crash {
    /// The launchd label.
    pub label: String,
    /// On the log's clock: only the time between two crashes means something.
    pub at_ms: u64,
    pub reason: String,
}

/// The daemons that crashed, from `log show --style compact`'s lines for [`crate::crash_drain::IOS_PREDICATE`]. Apps
/// are left out: an app that crashes is its own problem, and it is started by whoever uses it, not by launchd.
pub fn crashes(lines: &[String]) -> Vec<Crash> {
    crate::crash_drain::ios_ended_at(lines)
        .into_iter()
        .filter(|(_, app, _)| !app)
        .filter_map(|(stamp, _, e)| Some(Crash { label: e.process, at_ms: stamp_ms(&stamp)?, reason: e.reason }))
        .collect()
}

/// `2026-12-31 21:43:11.123` in ms, as if it were UTC: the log's zone doesn't matter between two stamps.
fn stamp_ms(stamp: &str) -> Option<u64> {
    let (date, time) = stamp.split_once(' ')?;
    let mut date = date.split('-').map(|n| n.parse::<u64>().ok());
    let (year, month, day) = (date.next()??, date.next()??, date.next()??);
    let (hms, ms) = time.split(' ').next()?.split_once('.')?;
    let mut hms = hms.split(':').map(|n| n.parse::<u64>().ok());
    let (h, m, s) = (hms.next()??, hms.next()??, hms.next()??);
    let ms: u64 = ms.get(..3)?.parse().ok()?;
    let days = sim_core::cert::days_from_civil(i64::try_from(year).ok()?, i64::try_from(month).ok()?, i64::try_from(day).ok()?);
    Some(((u64::try_from(days).ok()? * 24 + h) * 60 + m) * 60_000 + s * 1000 + ms)
}

/// The device's runtime.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Runtime {
    pub name: String,
    pub build: Option<String>,
    /// CoreSimulator can use it; its reason when not.
    pub available: bool,
    pub why: Option<String>,
    /// The runtime's folder, and whether it is there: an image that was unmounted takes it along.
    pub root: Option<String>,
    pub root_there: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Shutdown,
    /// Booting or booted: the service calls a device booted long before its boot is over.
    On,
    /// Creating, shutting down, or nothing the service names.
    Other,
}

/// A boot, as it stands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Boot {
    /// The last stage it reached (`boot_watch::Stage::phase`).
    pub stage: &'static str,
    /// What the service says it waits for, when it does.
    pub waits_for: Option<&'static str>,
    /// How long ago it began, when the service says.
    pub for_s: Option<u64>,
    /// The last stage was reached.
    pub ready: bool,
}

/// What CoreSimulator's boot status (`SimDeviceBootInfo.status`) says the boot waits for, as `simctl bootstatus` puts
/// it.
pub fn waits_for(status: u32) -> Option<&'static str> {
    match status {
        1 => Some("BackBoard"),
        2 => Some("the data migration"),
        4 => Some("the system app (SpringBoard)"),
        _ => None,
    }
}

/// What the host's verdict says (`host`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Host {
    /// `admit`, `hold` or `backoff`.
    pub verdict: String,
    pub reasons: Vec<String>,
}

/// What was read of a device.
#[derive(Clone, Debug, PartialEq)]
pub struct Facts {
    pub udid: String,
    pub state: State,
    /// How far the boot got, for one that is on.
    pub boot: Option<Boot>,
    pub runtime: Runtime,
    /// `Err`: why the device's log couldn't be read.
    pub crashes: Result<Vec<Crash>, String>,
    pub host: Host,
    /// The device shut itself down before, as `device_incidents` has it: Unix ms, and what was found.
    pub lost: Option<(u64, String)>,
}

/// A problem of a runtime that was reproduced here.
#[derive(Clone, Copy, Debug)]
pub struct Known {
    /// The runtime builds it was seen on.
    pub builds: &'static [&'static str],
    pub label: &'static str,
    /// What ends it, in words; `method` is the call, when there is one.
    pub fix: &'static str,
    pub method: Option<(&'static str, &'static str)>,
    /// How it was confirmed: what was run, where and when.
    pub confirmed: &'static str,
}

/// Problems reproduced on a simee host, newest first. Add one only after doing that, and say how.
pub const KNOWN: &[Known] = &[];

/// The worst status of `findings`; `info` counts as `ok`.
pub fn worst(findings: &[Finding]) -> Level {
    let has = |l: Level| findings.iter().any(|f| f.status == l);
    [Level::Fail, Level::Warn].into_iter().find(|&l| has(l)).unwrap_or(Level::Ok)
}

fn known<'a>(list: &'a [Known], build: Option<&str>, label: &str) -> Option<&'a Known> {
    list.iter().find(|k| k.label == label && build.is_some_and(|b| k.builds.contains(&b)))
}

fn row(id: &'static str, status: Level, finding: String, evidence: Value, fix: Option<Fix>) -> Finding {
    Finding { id, status, finding, evidence, fix }
}

/// The daemons that crashed [`LOOP`] times or more, the most often first: label, crashes, and crashes a minute
/// between the first and the last.
pub fn loops(crashes: &[Crash]) -> Vec<(&str, usize, f64)> {
    let mut by: BTreeMap<&str, Vec<u64>> = BTreeMap::new();
    for c in crashes {
        by.entry(&c.label).or_default().push(c.at_ms);
    }
    let mut out: Vec<(&str, usize, f64)> = by
        .into_iter()
        .filter(|(_, at)| at.len() >= LOOP)
        .map(|(label, at)| {
            let span = at.iter().max().zip(at.iter().min()).map_or(0, |(last, first)| last - first).max(1_000);
            (label, at.len(), (at.len() - 1) as f64 * 60_000.0 / span as f64)
        })
        .collect();
    out.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    out
}

/// What the facts say, the cause first: a runtime that is gone explains a boot that stands still and daemons that
/// crash, and a daemon or the host may explain the boot.
pub fn findings(f: &Facts) -> Vec<Finding> {
    findings_with(f, KNOWN)
}

fn findings_with(f: &Facts, list: &[Known]) -> Vec<Finding> {
    let mut out = vec![runtime(f)];
    match &f.crashes {
        Ok(crashes) => out.extend(daemons(f, crashes, list)),
        Err(why) => out.push(row(
            "daemons",
            Level::Info,
            format!("whether a daemon keeps crashing can't be told: {why}"),
            json!({"error": why}),
            None,
        )),
    }
    out.push(boot(f));
    out.push(host(f));
    out.extend(f.lost.as_ref().map(|(at, found)| {
        row(
            "shut_itself_down",
            Level::Warn,
            format!("the device shut down without being asked to: {found}"),
            json!({"at_ms": at}),
            Some(Fix::Method { method: "device_incidents", params: json!({"device": f.udid}) }),
        )
    }));
    out
}

fn runtime(f: &Facts) -> Finding {
    let r = &f.runtime;
    let evidence =
        json!({"runtime": r.name, "build": r.build, "available": r.available, "reason": r.why, "root": r.root, "root_there": r.root_there});
    let running = f.state == State::On;
    if r.root_there == Some(false) {
        let what = if running {
            "went away while the device runs: what it starts or loads now fails"
        } else {
            "isn't mounted: the device can't boot"
        };
        let fix = "xcrun simctl runtime scan-and-mount";
        return row("runtime", Level::Fail, format!("{}'s image {what}", r.name), evidence, Some(Fix::Command { command: fix.into() }));
    }
    if !r.available {
        let why = r.why.as_deref().unwrap_or("CoreSimulator gives no reason");
        let fix = Fix::Method { method: "runtimes", params: json!({"platform": "ios", "explain": true}) };
        return row("runtime", Level::Fail, format!("{} can't be used: {why}", r.name), evidence, Some(fix));
    }
    row("runtime", Level::Ok, format!("{} is there and can be used", r.name), evidence, None)
}

fn daemons(f: &Facts, crashes: &[Crash], list: &[Known]) -> Vec<Finding> {
    let found = loops(crashes);
    if found.is_empty() {
        let n = crashes.len();
        let text = match n {
            0 => format!("no daemon crashed in the last {WINDOW_S} s"),
            _ => format!("no daemon keeps crashing ({n} crash{} in the last {WINDOW_S} s)", if n == 1 { "" } else { "es" }),
        };
        return vec![row("daemons", Level::Ok, text, json!({"crashes": n, "window_s": WINDOW_S}), None)];
    }
    let one = |(label, n, rate): (&str, usize, f64)| {
        let of = crashes.iter().rev().find(|c| c.label == label);
        let known = known(list, f.runtime.build.as_deref(), label);
        let build = f.runtime.build.as_deref().unwrap_or("unknown build");
        let text = format!(
            "`{label}` keeps crashing: {n} times in the last {WINDOW_S} s, {rate:.1} a minute while it did; {}",
            match known {
                Some(k) => format!("known on {} ({build}): {}", f.runtime.name, k.fix),
                None => format!("not a known problem of {} ({build})", f.runtime.name),
            }
        );
        let fix = match known.and_then(|k| k.method) {
            Some((method, params)) => {
                let mut params: Value = serde_json::from_str(params).unwrap_or_default();
                params["device"] = json!(f.udid);
                Fix::Method { method, params }
            }
            // The report says why it crashes.
            None => Fix::Method { method: "crash_reports", params: json!({"device": f.udid, "details": true}) },
        };
        let evidence = json!({"label": label, "crashes": n, "per_minute": (rate * 10.0).round() / 10.0, "window_s": WINDOW_S,
            "reason": of.map(|c| &c.reason), "known": known.is_some(), "confirmed": known.map(|k| k.confirmed)});
        row("daemon_crash_loop", Level::Warn, text, evidence, Some(fix))
    };
    found.into_iter().map(one).collect()
}

fn boot(f: &Facts) -> Finding {
    let b = f.boot.clone().unwrap_or_default();
    let evidence = json!({"stage": f.boot.as_ref().map(|b| b.stage), "waits_for": b.waits_for, "for_s": b.for_s});
    let again = || Some(Fix::Method { method: "shutdown", params: json!({"device": f.udid}) });
    let at = match b.waits_for {
        Some(what) => format!("it waits for {what} (last stage reached: `{}`)", b.stage),
        None => format!("the last stage it reached is `{}`", b.stage),
    };
    match f.state {
        State::Shutdown => row("boot", Level::Info, "the device is shut down".into(), evidence, None),
        State::Other => row("boot", Level::Warn, "the device is in a state between shut down and booted".into(), evidence, again()),
        State::On if b.ready => row("boot", Level::Ok, "the boot finished".into(), evidence, None),
        State::On => match b.for_s {
            Some(s) if s >= STALLED_S => {
                row("boot", Level::Fail, format!("the boot has been going for {s} s and isn't over: {at}"), evidence, again())
            }
            _ => row("boot", Level::Info, format!("the device is booting: {at}"), evidence, None),
        },
    }
}

fn host(f: &Facts) -> Finding {
    let evidence = json!({"verdict": f.host.verdict, "reasons": f.host.reasons});
    if f.host.verdict == "admit" || f.host.verdict.is_empty() {
        return row("host", Level::Ok, "the host has room for its devices".into(), evidence, None);
    }
    let text = format!("the host is short of something every device on it needs: {}", f.host.reasons.join("; "));
    row("host", Level::Warn, text, evidence, Some(Fix::Method { method: "host", params: json!({}) }))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn healthy() -> Facts {
        Facts {
            udid: "U".into(),
            state: State::On,
            boot: Some(Boot { stage: "first_surface", ready: true, ..Boot::default() }),
            runtime: Runtime {
                name: "iOS 27.2".into(),
                build: Some("24C54".into()),
                available: true,
                root: Some("/r".into()),
                root_there: Some(true),
                ..Runtime::default()
            },
            crashes: Ok(Vec::new()),
            host: Host { verdict: "admit".into(), reasons: Vec::new() },
            lost: None,
        }
    }

    fn crash(label: &str, at_s: u64) -> Crash {
        Crash { label: label.into(), at_ms: at_s * 1000, reason: "SIGABRT".into() }
    }

    fn of<'a>(all: &'a [Finding], id: &str) -> &'a Finding {
        all.iter().find(|f| f.id == id).unwrap_or_else(|| panic!("no {id} in {all:?}"))
    }

    #[test]
    fn a_healthy_device_has_no_warning() {
        let all = findings(&healthy());
        assert_eq!(
            all.iter().map(|f| (f.id, f.status)).collect::<Vec<_>>(),
            ["runtime", "daemons", "boot", "host"].map(|i| (i, Level::Ok))
        );
        assert!(all.iter().all(|f| f.fix.is_none()));
        // Two crashes are an accident, and so are three daemons' one.
        let odd = Facts { crashes: Ok(vec![crash("a", 1), crash("a", 9), crash("b", 3), crash("c", 3)]), ..healthy() };
        assert_eq!(of(&findings(&odd), "daemons").status, Level::Ok);
    }

    #[test]
    fn a_daemon_that_keeps_crashing_is_named_with_its_rate() {
        let mut crashes: Vec<Crash> = (0..7).map(|n| crash("com.apple.identityservicesd", 100 + n * 10)).collect();
        crashes.extend([crash("com.apple.other", 1), crash("com.apple.other", 2)]);
        let f = Facts { crashes: Ok(crashes), ..healthy() };
        let all = findings(&f);
        let d = of(&all, "daemon_crash_loop");
        assert_eq!((d.status, &d.evidence["per_minute"], &d.evidence["known"]), (Level::Warn, &json!(6.0), &json!(false)));
        assert!(
            d.finding.contains("identityservicesd` keeps crashing: 7 times") && d.finding.contains("not a known problem"),
            "{}",
            d.finding
        );
        assert!(!all.iter().any(|f| f.finding.contains("com.apple.other")));
        let listed = [Known {
            builds: &["24C54"],
            label: "com.apple.identityservicesd",
            fix: "the slim profile turns it off",
            method: Some(("profile", r#"{"profile":"slim"}"#)),
            confirmed: "a test",
        }];
        let d = findings_with(&f, &listed);
        let d = of(&d, "daemon_crash_loop");
        assert!(d.finding.contains("known on iOS 27.2 (24C54): the slim profile"), "{}", d.finding);
        assert_eq!(d.fix, Some(Fix::Method { method: "profile", params: json!({"profile": "slim", "device": "U"}) }));
        let other = Facts { runtime: Runtime { build: Some("24D1".into()), ..f.runtime.clone() }, ..f };
        assert_eq!(of(&findings_with(&other, &listed), "daemon_crash_loop").evidence["known"], false, "another build");
    }

    #[test]
    fn a_runtime_that_went_away_comes_first() {
        let gone = Runtime { root_there: Some(false), ..healthy().runtime };
        let all = findings(&Facts { runtime: gone.clone(), ..healthy() });
        assert_eq!((all[0].id, all[0].status), ("runtime", Level::Fail));
        assert!(all[0].finding.contains("went away while the device runs"));
        let all = findings(&Facts { runtime: gone, state: State::Shutdown, boot: None, ..healthy() });
        assert!(all[0].finding.contains("can't boot"));
        let why = Runtime { available: false, why: Some("the profile was not found".into()), ..healthy().runtime };
        assert!(findings(&Facts { runtime: why, ..healthy() })[0].finding.contains("the profile was not found"));
    }

    #[test]
    fn a_boot_that_stands_still_names_its_stage() {
        let booting = |for_s| Facts {
            boot: Some(Boot { stage: "boot_requested", waits_for: Some("the data migration"), for_s, ready: false }),
            ..healthy()
        };
        let all = findings(&booting(Some(STALLED_S)));
        assert_eq!(of(&all, "boot").status, Level::Fail);
        assert!(of(&all, "boot").finding.contains("waits for the data migration (last stage reached: `boot_requested`)"));
        assert_eq!(of(&findings(&booting(Some(20))), "boot").status, Level::Info);
        assert_eq!(of(&findings(&booting(None)), "boot").status, Level::Info, "since when isn't known");
    }

    #[test]
    fn launchds_lines_are_daemons_with_a_time() {
        let line = |at: &str, job: &str, why: &str| format!("{at} Df launchd_sim[1:2] [{job} [77]:] exited due to {why}, ran for 20ms");
        let lines = [
            "Timestamp               Ty Process[PID:TID]".to_owned(),
            line("2026-12-31 23:59:59.500", "user/501/com.apple.x", "SIGSEGV | sent by exc handler[77]"),
            line("2027-01-01 00:00:01.000", "user/501/com.apple.x", "SIGSEGV | sent by exc handler[78]"),
            line("2027-01-01 00:00:02.000", "user/501/com.apple.y", "SIGKILL | sent by me[1]"),
            line("2027-01-01 00:00:03.000", "user/501/UIKitApplication:com.example.app[a1][rb-legacy]", "SIGSEGV | sent by exc handler[9]"),
        ];
        let got = crashes(&lines);
        assert_eq!(got.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["com.apple.x", "com.apple.x"], "{got:?}");
        assert_eq!(got[1].at_ms - got[0].at_ms, 1500);
    }

    #[test]
    fn the_host_the_log_and_the_past_have_their_say() {
        let f = Facts {
            host: Host { verdict: "hold".into(), reasons: vec!["memory: pressure is critical".into()] },
            crashes: Err("log show timed out".into()),
            lost: Some((5, "its runtime was unmounted".into())),
            ..healthy()
        };
        let all = findings(&f);
        assert!(of(&all, "host").finding.contains("pressure is critical"));
        assert_eq!(of(&all, "daemons").status, Level::Info);
        assert!(of(&all, "shut_itself_down").finding.contains("unmounted"));
    }
}
