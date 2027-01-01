//! `device_resources` on iOS (#2519): launchd's own overrides (`disable`, `enable`), and the jobs stopped
//! or started now (`bootout`, `bootstrap`). What was off before is kept in the ledger `profile` keeps
//! ([`apply_recorded`]), one entry per resource, so `restore` leaves a job another profile holds.
//!
//! Two backends (#2428): native is the device's launchctl through CoreSimulator, stock `simctl spawn`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::device::DeviceState;
use sim_core::platform::Platform;
use sim_coresim::Device;
use sim_guest::device_resources::{self as res, Launchd, Parts, Request, Resource, State};

use super::{DeviceLaunchctl, Launchctl, Profile, Session, apply_recorded, launchctl_refused, simctl_for};
use crate::params::err;

/// How long launchd may take to unload or load what it was told to.
const SETTLE: Duration = Duration::from_secs(10);
const STOCK_LIMIT: Duration = Duration::from_secs(30);

/// The table as `profile`'s rows, for the ledger's undo.
pub(super) fn profiles() -> impl Iterator<Item = (&'static str, &'static [&'static str])> {
    res::IOS.iter().map(|r| (r.name, labels(r)))
}

fn labels(r: &Resource) -> &'static [&'static str] {
    match r.parts {
        Parts::Jobs(labels) => labels,
        _ => &[],
    }
}

/// The property list of each of the table's jobs the runtime at `root` has.
fn installed(root: &Path) -> BTreeMap<&'static str, PathBuf> {
    let mut found = BTreeMap::new();
    for dir in ["LaunchDaemons", "LaunchAgents", "LaunchAngels"] {
        // Not every runtime has all three.
        let Ok(entries) = std::fs::read_dir(root.join("System/Library").join(dir)) else { continue };
        for entry in entries.flatten() {
            if let Some(label) = entry.file_name().to_str().and_then(res::label_of) {
                found.entry(label).or_insert_with(|| entry.path());
            }
        }
    }
    found
}

struct Jobs<'a, L> {
    ctl: L,
    ledger: &'a Path,
    installed: BTreeMap<&'static str, PathBuf>,
    settle: Duration,
}

/// What `r` turns off, as the ledger records a profile: jobs alone.
fn jobs_of(r: &'static Resource) -> Profile {
    Profile { name: r.name, disabled: labels(r), stops_posters: false }
}

impl<L: Launchctl> Jobs<'_, L> {
    fn read(&mut self) -> Result<Launchd, String> {
        let mut text = |args: &[&str]| -> Result<String, String> {
            let out = self.ctl.run(args)?;
            if launchctl_refused(&out.stderr) {
                return Err(format!("launchctl {}: {}", args.join(" "), out.stderr.trim()));
            }
            Ok(out.stdout)
        };
        Ok(Launchd::read(&text(&["list"])?, &text(&["print-disabled", "system"])?))
    }

    fn parts(&self, now: &Launchd, r: &Resource) -> BTreeMap<&'static str, State> {
        labels(r).iter().map(|l| (*l, now.state(l, self.installed.contains_key(l)))).collect()
    }

    fn state(&self, now: &Launchd, r: &Resource) -> State {
        State::of(self.parts(now, r).into_values())
    }

    /// Loads the jobs of `r` that launchd allows and doesn't have: an enabled job is otherwise loaded by
    /// the next boot.
    fn start(&mut self, r: &Resource) -> Result<(), String> {
        let now = self.read()?;
        for label in labels(r).iter().filter(|l| !now.loaded(l) && !now.disabled(l)) {
            if let Some(plist) = self.installed.get(label).and_then(|p| p.to_str()) {
                // Refused when it loaded meanwhile: the state read after says.
                self.ctl.run(&["bootstrap", "system", plist])?;
            }
        }
        Ok(())
    }

    fn turn_off(&mut self, r: &'static Resource) -> Result<(), String> {
        apply_recorded(self.ledger, &jobs_of(r), false, &mut self.ctl).map(drop)
    }

    /// On whatever turned it off: a caller who names it means it.
    fn turn_on(&mut self, r: &'static Resource) -> Result<(), String> {
        apply_recorded(self.ledger, &jobs_of(r), true, &mut self.ctl)?;
        let now = self.read()?;
        for label in labels(r).iter().filter(|l| now.disabled(l)) {
            self.ctl.run(&["enable", &format!("system/{label}")])?;
        }
        self.start(r)
    }

    /// Reads until `done` or the time is up.
    fn settled(&mut self, done: impl Fn(&Self, &Launchd) -> bool) -> Result<Launchd, String> {
        let until = Instant::now() + self.settle;
        loop {
            let now = self.read()?;
            if done(self, &now) || Instant::now() >= until {
                return Ok(now);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn call(&mut self, req: &Request) -> Result<Value, String> {
        let before = self.read()?;
        // Everything that can be refused, before the first change.
        for (r, on) in &req.set {
            if self.state(&before, r) == State::Missing {
                return Err(format!("this runtime has no `{}` ({})", r.name, labels(r).join(", ")));
            }
            if let Some(why) = res::hazard(r).filter(|_| !on && labels(r).iter().any(|l| before.loaded(l))) {
                return Err(format!("`{}` can't be turned off on a running device: {why}", r.name));
            }
        }
        let mut restored = Vec::new();
        let now = if req.restore {
            let applied = super::read_ledger(self.ledger)?.applied;
            for r in res::IOS.iter().filter(|r| applied.iter().any(|a| a == r.name)) {
                apply_recorded(self.ledger, &jobs_of(r), true, &mut self.ctl)?;
                self.start(r)?;
                restored.push(r);
            }
            // A job another profile holds, or that was off before, stays off: neither is `Mixed`.
            self.settled(|s, now| restored.iter().all(|r| s.parts(now, r).values().all(|p| *p != State::Mixed)))?
        } else if req.set.is_empty() {
            before.clone()
        } else {
            for (r, on) in &req.set {
                let already = if *on { State::On } else { State::Off };
                if self.state(&before, r) != already {
                    if *on { self.turn_on(r)? } else { self.turn_off(r)? }
                }
            }
            let reached = |s: &Self, now: &Launchd, r: &Resource, on: bool| s.state(now, r) == if on { State::On } else { State::Off };
            let now = self.settled(|s, now| req.set.iter().all(|(r, on)| reached(s, now, r, *on)))?;
            if let Some((r, on)) = req.set.iter().find(|(r, on)| !reached(self, &now, r, *on)) {
                let left: Vec<String> = self.parts(&now, r).iter().map(|(l, s)| format!("{l} {}", s.name())).collect();
                return Err(format!("`{}` isn't {} after launchd was told: {}", r.name, if *on { "on" } else { "off" }, left.join(", ")));
            }
            now
        };
        let shown = if req.restore { restored.clone() } else { req.shown(Platform::Ios) };
        let changed: Vec<&str> = shown.iter().filter(|r| self.state(&before, r) != self.state(&now, r)).map(|r| r.name).collect();
        let resources: serde_json::Map<String, Value> = shown
            .iter()
            .map(|r| {
                let parts = self.parts(&now, r);
                let state = State::of(parts.values().copied()).name();
                let parts: BTreeMap<&str, &str> = parts.into_iter().map(|(l, s)| (l, s.name())).collect();
                (r.name.to_owned(), json!({"state": state, "about": r.about, "parts": parts}))
            })
            .collect();
        Ok(json!({"resources": resources, "changed": changed}))
    }
}

fn booted(d: Device) -> Result<Device, String> {
    if d.state() != DeviceState::Booted {
        return Err(format!("{} isn't booted; boot it first", d.info().name));
    }
    Ok(d)
}

fn on<L: Launchctl>(d: &Device, ctl: L, req: &Request) -> Result<Value, String> {
    let root = d.runtime_root().map_err(err)?;
    let ledger = sim_core::launchd::ledger_path(&d.info().udid);
    Jobs { ctl, ledger: &ledger, installed: installed(Path::new(&root)), settle: SETTLE }.call(req)
}

pub(super) fn call(s: &mut Session, p: &Value) -> Result<Value, String> {
    let req = Request::parse(Platform::Ios, p)?;
    crate::backend::run(
        "device_resources",
        Platform::Ios,
        p,
        s,
        |_| None,
        (|s: &mut Session| booted(s.device(p)?), |_: &mut Session, d: Device| on(&d, DeviceLaunchctl(&d), &req)),
        (
            |s: &mut Session| super::foreground_stock_check(s, p),
            |_: &mut Session, d: Device| {
                let simctl = |args: &[&str]| -> Result<sim_coresim::ExecOutput, String> {
                    let mut cmd = simctl_for(&d);
                    cmd.args(["spawn", &d.info().udid, "launchctl"]).args(args);
                    let out = crate::memtools::run_command(cmd, "simctl spawn launchctl", STOCK_LIMIT)?;
                    Ok(sim_coresim::ExecOutput { pid: 0, stdout: out.stdout, stderr: out.stderr, ..Default::default() })
                };
                on(&d, simctl, &req)
            },
        ),
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// A launchd that keeps overrides and what is loaded.
    struct Fake {
        loaded: Vec<String>,
        off: BTreeMap<String, bool>,
        ran: Vec<String>,
        /// A job `bootout` doesn't stop.
        stuck: &'static str,
    }

    impl Fake {
        fn run(&mut self, args: &[&str]) -> Result<sim_coresim::ExecOutput, String> {
            self.ran.push(args.join(" "));
            let label = |target: &str| target.trim_start_matches("system/").to_owned();
            let stdout = match args {
                ["list"] => {
                    self.loaded.iter().map(|l| format!("7\t0\t{l}\n")).fold("PID\tStatus\tLabel\n".to_owned(), |all, line| all + &line)
                }
                ["print-disabled", _] => {
                    let line = |(l, off): (&String, &bool)| format!("\t\"{l}\" => {}\n", if *off { "disabled" } else { "enabled" });
                    format!("disabled services = {{\n{}}}\n", self.off.iter().map(line).collect::<String>())
                }
                ["disable", t] => {
                    self.off.insert(label(t), true);
                    String::new()
                }
                ["enable", t] => {
                    self.off.insert(label(t), false);
                    String::new()
                }
                ["bootout", t] => {
                    let l = label(t);
                    self.loaded.retain(|x| *x != l || l == self.stuck);
                    String::new()
                }
                ["bootstrap", _, plist] => {
                    self.loaded.push(res::label_of(plist.rsplit('/').next().unwrap()).unwrap().to_owned());
                    String::new()
                }
                other => return Err(format!("fake launchctl: {other:?}")),
            };
            Ok(sim_coresim::ExecOutput { pid: 0, stdout, ..Default::default() })
        }
    }

    struct Bench {
        launchd: Fake,
        dir: sim_core::scratch::Scratch,
    }

    impl Bench {
        fn new() -> Bench {
            let loaded =
                ["com.apple.chronod", "com.apple.liveactivitiesd", "com.apple.calaccessd", "com.apple.homed", "com.apple.homeeventsd"];
            let launchd = Fake { loaded: loaded.map(str::to_owned).to_vec(), off: BTreeMap::new(), ran: Vec::new(), stuck: "" };
            Bench { launchd, dir: sim_core::scratch::Scratch::new("simee-resources") }
        }

        fn call(&mut self, p: &Value) -> Result<Value, String> {
            let installed =
                ["com.apple.chronod", "com.apple.liveactivitiesd", "com.apple.calaccessd", "com.apple.homed", "com.apple.homeeventsd"];
            let installed = installed.map(|l| (l, PathBuf::from(format!("/r/{l}.plist")))).into_iter().collect();
            let ledger = self.dir.join("d").join("ledger");
            let ctl = |args: &[&str]| self.launchd.run(args);
            Jobs { ctl, ledger: &ledger, installed, settle: Duration::ZERO }.call(&Request::parse(Platform::Ios, p)?)
        }
    }

    #[test]
    fn a_resource_goes_off_is_read_back_and_comes_back() {
        let mut b = Bench::new();
        let off = b.call(&json!({"resources": {"widgets": false, "home_services": false}})).unwrap();
        assert_eq!(off["resources"]["home_services"]["parts"]["com.apple.homeeventsd"], "off", "{off}");
        assert_eq!(off["changed"], json!(["widgets", "home_services"]));
        let all = b.call(&json!({})).unwrap();
        assert_eq!((all["resources"]["widgets"]["state"].as_str(), all["changed"].clone()), (Some("off"), json!([])));
        assert_eq!(all["resources"]["news_services"]["state"], "missing");
        let back = b.call(&json!({"restore": true})).unwrap();
        assert_eq!(back["changed"], json!(["widgets", "home_services"]), "{back}");
        assert!(b.launchd.ran.contains(&"bootstrap system /r/com.apple.chronod.plist".to_owned()));
        assert_eq!(b.call(&json!({"restore": true})).unwrap()["resources"], json!({}), "nothing left to restore");
    }

    #[test]
    fn restore_leaves_what_was_off_before_and_a_named_one_comes_on_anyway() {
        let mut b = Bench::new();
        b.launchd.off.insert("com.apple.homed".into(), true);
        b.launchd.loaded.retain(|l| l != "com.apple.homed");
        b.call(&json!({"resources": {"home_services": false}})).unwrap();
        let back = b.call(&json!({"restore": true})).unwrap();
        assert_eq!(back["resources"]["home_services"]["parts"], json!({"com.apple.homed": "off", "com.apple.homeeventsd": "on"}));
        let on = b.call(&json!({"resources": {"home_services": true}})).unwrap();
        assert_eq!(on["resources"]["home_services"]["state"], "on");
    }

    #[test]
    fn what_can_t_be_done_is_refused_before_any_change() {
        let mut b = Bench::new();
        let e = b.call(&json!({"resources": {"widgets": false, "calendar_services": false}})).unwrap_err();
        assert!(e.contains("can't be turned off on a running device"), "{e}");
        let e = b.call(&json!({"resources": {"widgets": false, "news_services": false}})).unwrap_err();
        assert!(e.contains("this runtime has no `news_services`"), "{e}");
        assert!(!b.launchd.ran.iter().any(|c| c.starts_with("disable")), "{:?}", b.launchd.ran);
        b.launchd.stuck = "com.apple.chronod";
        let e = b.call(&json!({"resources": {"widgets": false}})).unwrap_err();
        assert!(e.contains("`widgets` isn't off after launchd was told: com.apple.chronod mixed"), "{e}");
    }
}
