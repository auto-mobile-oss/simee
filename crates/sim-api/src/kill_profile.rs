//! `fault {kind: kill_profile}` (#2514): the steps of a `sim_core::kill_profile` run one by one, each
//! recorded like a fault of its own, so `on: false` and `reset` put back what the app and the device
//! had before.

use std::path::Path;
use std::time::Duration;

use serde_json::{Map, Value, json};
use sim_core::fault::{self, Argv, Kind};
use sim_core::kill_profile::{self as core, Act, Profile};
use sim_core::{android_settings, app_ops, foreground};

use crate::android_fault::{Plan, Shell, apply, read_record, read_state, record_lock, run, write_record};

/// How long another app has to come to the front, and the screen to go off.
const TURN: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(250);

fn argv(words: &[&str]) -> Argv {
    words.iter().map(|w| (*w).to_owned()).collect()
}

/// What `fault_state {profiles: true}` lists.
pub(crate) fn catalog() -> Value {
    let all: Vec<Value> = core::PROFILES
        .iter()
        .map(|p| {
            let steps: Vec<&str> = p.steps.iter().map(|s| s.name()).collect();
            json!({"id": p.id, "description": p.description, "steps": steps, "gaps": p.gaps, "evidence": p.evidence.as_str(), "source": p.source})
        })
        .collect();
    json!(all)
}

/// Runs the profile's steps, stopping at the first that fails.
pub(crate) fn run_profile(
    sh: &impl Shell,
    record_path: Option<&Path>,
    profile: &Profile,
    package: &str,
    on: bool,
) -> Result<Value, String> {
    let mut run_it = Run { sh, record_path, package, ran: Vec::new(), wait: std::thread::sleep };
    let (mut steps, mut results) = (Vec::new(), Vec::new());
    for act in profile.steps_for(on) {
        let done = run_it.step(act, on).map_err(|e| format!("kill profile `{}`, step {}: {e}", profile.id, act.name()))?;
        results.push(Value::Object(done));
        steps.push(act.name());
    }
    let record = read_record(record_path)?;
    let state = serde_json::to_value(read_state(sh, &record)?).map_err(|e| e.to_string())?;
    Ok(json!({"kind": "kill_profile", "profile": profile.id, "on": on, "steps": steps, "results": results,
        "commands": run_it.ran, "state": state}))
}

struct Run<'a, S: Shell> {
    sh: &'a S,
    record_path: Option<&'a Path>,
    package: &'a str,
    ran: Vec<String>,
    /// A wait; a test passes its own.
    wait: fn(Duration),
}

impl<S: Shell> Run<'_, S> {
    /// Runs one step (or puts it back) and answers what there is to say of it.
    fn step(&mut self, act: Act, on: bool) -> Result<Map<String, Value>, String> {
        let package = self.package.to_owned();
        let mut out = Map::new();
        match act {
            Act::Fault(kind, value) => {
                let plan = match kind {
                    Kind::Doze => Plan::Doze(on),
                    Kind::StandbyBucket => Plan::StandbyBucket { package, bucket: value.filter(|_| on).map(fault::bucket).transpose()? },
                    Kind::Hibernate => Plan::Hibernate { package, on },
                    Kind::Kill => Plan::Kill { package },
                    other => return Err(format!("a profile can't run `{}`", other.name())),
                };
                let done = apply(self.sh, self.record_path, &plan)?;
                self.ran.extend(done["commands"].as_array().into_iter().flatten().filter_map(|c| c.as_str().map(str::to_owned)));
                for key in ["bucket", "requested", "note"] {
                    if let Some(v) = done.get(key).filter(|v| !v.is_null()) {
                        out.insert(key.into(), v.clone());
                    }
                }
            }
            Act::Unplug => self.unplug(on)?,
            Act::AppOp { op, mode, uid } => self.app_op(op, mode, uid, on, &mut out)?,
            Act::Revoke { notifications_only } => self.permissions(notifications_only, on, &mut out)?,
            Act::OtherApp => self.other_app(&mut out)?,
            Act::ScreenOff { seconds } => self.screen(seconds, on)?,
            Act::BootReceivers => {
                let dump = self.run(&android_settings::package_get(&package))?;
                let alarms = self.run(&argv(&["dumpsys", "alarm"]))?;
                out.insert("boot".into(), json!(core::boot(&dump, &alarms, &package)?));
            }
            Act::Home => {
                self.run(&argv(&["input", "keyevent", "KEYCODE_HOME"]))?;
                self.leaves("Home was pressed", &mut out)?;
            }
            Act::ForceStop => drop(self.run(&argv(&["am", "force-stop", &package]))?),
        }
        Ok(out)
    }

    fn run(&mut self, argv: &Argv) -> Result<String, String> {
        run(self.sh, argv, &mut self.ran)
    }

    /// Changes the record under its lock.
    fn record<T>(&self, f: impl FnOnce(&mut fault::Record) -> T) -> Result<T, String> {
        let lock = self.record_path.map(record_lock);
        let _held = lock.as_ref().map(|l| l.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        let mut record = read_record(self.record_path)?;
        let out = f(&mut record);
        write_record(self.record_path, &record)?;
        Ok(out)
    }

    fn unplug(&mut self, on: bool) -> Result<(), String> {
        if on {
            // Recorded first: a call that dies half way is one a reset can undo.
            self.record(|r| r.unplugged = true)?;
            return self.run(&argv(&["dumpsys", "battery", "unplug"])).map(drop);
        }
        let record = self.record(|r| {
            r.unplugged = false;
            r.clone()
        })?;
        let now = read_state(self.sh, &record)?;
        // Doze, battery saver or an inactive app may still need it unplugged.
        match fault::replug(&now, &record) {
            Some(argv) => self.run(&argv).map(drop),
            None => Ok(()),
        }
    }

    fn app_op(&mut self, op: &str, mode: &str, uid: bool, on: bool, out: &mut Map<String, Value>) -> Result<(), String> {
        let package = self.package.to_owned();
        let get = argv(&["appops", "get", &package, op]);
        out.insert("op".into(), json!(op));
        if !on {
            // One simee never set is left as it is.
            let Some(before) = self.record(|r| r.op_before(&package, op))? else { return Ok(()) };
            self.run(&core::app_op(&package, op, &before, uid))?;
            self.record(|r| r.forget_op(&package, op))?;
            out.insert("mode".into(), json!(before));
            return Ok(());
        }
        let scope = if uid { app_ops::Scope::Uid } else { app_ops::Scope::Package };
        let listed = app_ops::parse(&self.run(&get)?);
        let was = listed.iter().find(|o| o.op == op && o.scope == Some(scope)).map_or_else(|| "default".to_owned(), |o| o.mode.clone());
        self.record(|r| r.note_op(&package, op, uid, &was))?;
        self.run(&core::app_op(&package, op, mode, uid))?;
        let now = app_ops::mode_of(&app_ops::parse(&self.run(&get)?), op);
        if now != mode {
            out.insert("note".into(), json!(format!("the command ran, but Android keeps {op} at {now} for `{package}`, not {mode}")));
        }
        out.insert("mode".into(), json!(now));
        Ok(())
    }

    fn granted(&mut self) -> Result<Vec<String>, String> {
        let dump = self.run(&android_settings::package_get(self.package))?;
        let state = android_settings::parse_package(&dump, self.package)?;
        Ok(state.runtime.into_iter().filter(|p| state.granted.get(p) == Some(&true)).collect())
    }

    fn permissions(&mut self, notifications_only: bool, on: bool, out: &mut Map<String, Value>) -> Result<(), String> {
        const POST: &str = "android.permission.POST_NOTIFICATIONS";
        let package = self.package.to_owned();
        let of = |p: &String| !notifications_only || p == POST;
        if !on {
            let back: Vec<String> = self.record(|r| r.revoked(&package))?.into_iter().filter(of).collect();
            for p in &back {
                self.run(&argv(&["pm", "grant", &package, p]))?;
                self.record(|r| r.forget_revoked(&package, p))?;
            }
            out.insert("granted".into(), json!(back));
            return Ok(());
        }
        let held: Vec<String> = self.granted()?.into_iter().filter(of).collect();
        self.record(|r| r.note_revoked(&package, &held))?;
        for p in &held {
            self.run(&argv(&["pm", "revoke", &package, p]))?;
        }
        let kept: Vec<String> = self.granted()?.into_iter().filter(|p| held.contains(p)).collect();
        if !kept.is_empty() {
            out.insert("note".into(), json!(format!("the command ran, but `{package}` keeps {}", kept.join(", "))));
        }
        for p in &kept {
            self.record(|r| r.forget_revoked(&package, p))?;
        }
        out.insert("revoked".into(), json!(held.iter().filter(|p| !kept.contains(p)).collect::<Vec<_>>()));
        Ok(())
    }

    fn other_app(&mut self, out: &mut Map<String, Value>) -> Result<(), String> {
        self.run(&argv(&["am", "start", "-a", core::SETTINGS]))?;
        self.leaves("Settings was opened", out)
    }

    /// Waits until another app is in front. `did` says what was to bring it there.
    fn leaves(&mut self, did: &str, out: &mut Map<String, Value>) -> Result<(), String> {
        let read = argv(&["dumpsys", "activity", "activities"]);
        let front = self.until(&read, |dump| foreground::resumed(dump, 0).map(|r| r.package))?;
        match front {
            Some(f) if f != self.package => {
                out.insert("front".into(), json!(f));
                Ok(())
            }
            Some(f) => Err(format!("{did}, and `{f}` is still in front")),
            None => Err(format!("{did}, and the device names no app in front")),
        }
    }

    /// Reads until something other than the app itself is named, or time is up.
    fn until(&mut self, read: &Argv, find: impl Fn(&str) -> Option<String>) -> Result<Option<String>, String> {
        for _ in 0..TURN.as_millis() / POLL.as_millis() {
            let found = find(&self.run(read)?);
            if found.as_deref().is_some_and(|f| f != self.package) {
                return Ok(found);
            }
            (self.wait)(POLL);
        }
        Ok(find(&self.run(read)?))
    }

    fn screen(&mut self, seconds: u64, on: bool) -> Result<(), String> {
        let read = argv(&["dumpsys", "power"]);
        if !on {
            if self.record(|r| std::mem::take(&mut r.screen_off))? {
                self.run(&argv(&["input", "keyevent", "KEYCODE_WAKEUP"]))?;
            }
            return Ok(());
        }
        let awake = foreground::awake(&self.run(&read)?).ok_or("`dumpsys power` doesn't say whether the screen is on")?;
        if awake {
            self.record(|r| r.screen_off = true)?;
            self.run(&argv(&["input", "keyevent", "KEYCODE_SLEEP"]))?;
            let state = |dump: &str| foreground::awake(dump).filter(|on| !on).map(|_| "off".to_owned());
            if self.until(&read, state)?.is_none() {
                return Err(format!("the screen is still on {} s after KEYCODE_SLEEP", TURN.as_secs()));
            }
        }
        let mut left = Duration::from_secs(seconds);
        while !left.is_zero() {
            if crate::progress::call_canceled() {
                return Err("canceled while the screen was off; `on: false` wakes it".into());
            }
            (self.wait)(POLL);
            left = left.saturating_sub(POLL);
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "kill_profile_tests.rs"]
mod tests;
