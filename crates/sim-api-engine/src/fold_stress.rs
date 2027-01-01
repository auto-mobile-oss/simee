//! `fold_stress` (#6421): opens and closes a foldable through a seeded sequence of sweeps, stops and reversals
//! (`sim_core::fold_stress::plan`) with one app in front, and after each rest checks that the app is the process it
//! was, in front, and laid out for the screen in use. It ends at the first fault, with what was found, a screenshot
//! and the seed and step that find it again, and puts the hinge back.
//!
//! - **The hinge.** While it moves, each angle is sent as a slider's would be: `fold {continuous}` on iOS, the
//!   console's hinge sensor on Android, whose `fold` waits for the panels to swap and so can't be turned around
//!   midway. At a rest `fold` says the angle, and waits.
//! - **The screens.** Their sizes are read as each shows, rather than taken from a table.
//! - **Android locks as it closes.** A device that shows its lock screen after a rest is unlocked before the app is
//!   looked at: that is the device's own rule, not the app's fault.

use std::path::PathBuf;

use serde_json::{Map, Value, json};
use sim_core::fold_stress::{CLOSED, Fault, MAX_CYCLES, Move, OPEN, Size, Step, angles, layout, plan};
use sim_core::platform::Platform;

use crate::by_selector::{Io, parsed};
use crate::params::{need_str, opt_u64};

const CYCLES: u64 = 10;
/// An angle every 1/30 s, as Xcode's hinge slider sends them.
const EVERY_MS: u64 = 33;
/// How long after a rest the app has to be right: the screens swap within a second, and a fold's animation ends.
const SETTLE_MS: u64 = 5_000;
/// How long SpringBoard keeps a plain `fold`'s pose, and how often the angle is sent again meanwhile.
const LOCK_MS: u64 = sim_core::duo::SWEEP_LOCK_S * 1_000;
const AGAIN_MS: u64 = 2_500;
const POLL_MS: u64 = 150;
const LAUNCH_MS: u64 = 15_000;
/// How long a crash's report may take to be filed.
const REPORT_MS: u64 = 20_000;

#[derive(Debug)]
pub struct Request {
    app: String,
    cycles: u64,
    seed: u64,
}

impl Request {
    pub fn parse(p: &Value) -> Result<Request, String> {
        let cycles = opt_u64(p, "cycles").unwrap_or(CYCLES);
        if !(1..=MAX_CYCLES).contains(&cycles) {
            return Err(format!("`cycles` must be 1 to {MAX_CYCLES}, not {cycles}"));
        }
        // JSON numbers past 2^53 don't survive every client.
        let seed = opt_u64(p, "seed").unwrap_or_else(|| sim_core::device_lease_store::now_ms() % 1_000_000);
        if seed > 1 << 53 {
            return Err(format!("`seed` must be at most 2^53, not {seed}"));
        }
        Ok(Request { app: need_str(p, "bundle_id")?.to_owned(), cycles, seed })
    }
}

/// Whether two sizes are one screen's, whichever way up.
fn turned(a: Size, b: Size) -> bool {
    a == b || a == (b.1, b.0)
}

struct Run<'a> {
    io: &'a mut dyn Io,
    platform: Platform,
    /// What every call names the device by.
    device: Map<String, Value>,
    app: &'a str,
    at: f64,
    pid: i64,
    /// Known once it has shown.
    closed: Option<Size>,
    open: Size,
    checks: u64,
    /// Where the fault's picture goes, and whether it is there.
    picture: Option<PathBuf>,
    taken: bool,
}

/// Runs it on the device `io` is. `picture` is where a fault's screenshot goes.
pub fn run(io: &mut dyn Io, platform: Platform, picture: Option<PathBuf>, p: &Value, req: &Request) -> Result<Value, String> {
    let keep = ["device", "platform", "set"];
    let names = keep.iter().filter_map(|k| p.get(*k).filter(|v| !v.is_null()).map(|v| ((*k).to_owned(), v.clone()))).collect();
    let start = io.now_ms();
    let mut r =
        Run { io, platform, device: names, app: &req.app, at: OPEN, pid: 0, closed: None, open: (0, 0), checks: 0, picture, taken: false };
    let (first, angle) = (r.screen()?, r.angle());
    // Every foldable refuses or answers here, before anything else is changed.
    r.rest(OPEN)?;
    r.learn()?;
    let ended = r.stress(req);
    // The hinge goes back whatever happened.
    let back = angle.unwrap_or(if turned(first, r.open) { OPEN } else { CLOSED });
    let restored = r.rest(back);
    let (steps, failure, canceled) = ended?;
    restored.map_err(|e| format!("the run is over, but the hinge couldn't be put back to {back}: {e}"))?;
    let size = |(w, h): Size| json!({"width": w, "height": h});
    let mut out = json!({
        "app": req.app, "seed": req.seed, "cycles": req.cycles, "passed": failure.is_none() && !canceled, "steps": steps, "checks": r.checks,
        "screens": {"closed": r.closed.map(size), "open": size(r.open)}, "hinge": back, "duration_ms": r.io.now_ms().saturating_sub(start),
    });
    if canceled {
        out["canceled"] = json!(true);
    }
    if let Some((step, fault, resting)) = failure {
        let crash = (fault.id == "not_running").then(|| r.crash(start)).flatten();
        out["failure"] = json!({"step": step.step, "cycle": step.cycle, "kind": step.kind, "moves": step.moves, "angle": resting, "id": fault.id,
            "finding": fault.finding, "evidence": fault.evidence, "crash": crash, "screenshot": r.picture.as_ref().filter(|_| r.taken).map(|p| p.display().to_string())});
        // No more cycles than it takes to get there.
        out["again"] = json!({"bundle_id": req.app, "seed": req.seed, "cycles": step.cycle});
    }
    Ok(out)
}

/// One picture a device: the last run's.
pub fn picture(device: &str) -> Option<PathBuf> {
    let name: String = device.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' }).collect();
    Some(sim_core::state_dir::state_dir()?.join("fold-stress").join(format!("{name}.png")))
}

type Ended = (u64, Option<(Step, Fault, f64)>, bool);

impl Run<'_> {
    fn send(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let mut call = self.device.clone();
        call.extend(params.as_object().cloned().unwrap_or_default());
        self.io.send(method, Value::Object(call))
    }

    fn screen(&mut self) -> Result<Size, String> {
        self.size_of(json!({}))
    }

    /// The size of the screen in use, or of the one `which` names.
    fn size_of(&mut self, which: Value) -> Result<Size, String> {
        let s = self.send("screen", which)?;
        let side = |k: &str| s[k].as_i64().and_then(|n| i32::try_from(n).ok()).ok_or_else(|| format!("`screen` gave no {k}"));
        Ok((side("width")?, side("height")?))
    }

    /// Both screens' sizes, with the device just told to open. iOS names each one, so a swap slower than usual isn't
    /// taken for the open screen; Android says only what is in use.
    fn learn(&mut self) -> Result<(), String> {
        if self.platform == Platform::Ios {
            self.open = self.size_of(json!({"display": "inner"}))?;
            self.closed = Some(self.size_of(json!({"display": "outer"}))?);
            // Another tool's sweep holds its pose too, and nothing says so: an angle that had no effect is sent again.
            let (start, mut asked) = (self.io.now_ms(), self.io.now_ms());
            while !turned(self.screen()?, self.open) && self.io.now_ms().saturating_sub(start) < LOCK_MS + SETTLE_MS {
                self.io.sleep_ms(POLL_MS);
                if self.io.now_ms().saturating_sub(asked) >= AGAIN_MS {
                    self.rest(OPEN - 5.0)?;
                    self.rest(OPEN)?;
                    asked = self.io.now_ms();
                }
            }
        }
        let shown = self.still()?;
        if self.platform != Platform::Ios {
            self.open = shown;
        }
        Ok(())
    }

    /// The screen once the swap that a fold may have started is over: the same for a second.
    fn still(&mut self) -> Result<Size, String> {
        let (mut last, mut since, start) = (self.screen()?, self.io.now_ms(), self.io.now_ms());
        loop {
            self.io.sleep_ms(POLL_MS);
            let (now, at) = (self.screen()?, self.io.now_ms());
            if now != last {
                (last, since) = (now, at);
            } else if at.saturating_sub(since) >= 1_000 || at.saturating_sub(start) >= SETTLE_MS {
                return Ok(now);
            }
        }
    }

    /// The hinge's angle now, where the device says (Android).
    fn angle(&mut self) -> Option<f64> {
        if self.platform != Platform::Android {
            return None;
        }
        self.send("info", json!({})).ok()?["profile"]["fold"]["angle"].as_f64()
    }

    /// Puts the hinge at `to` and waits for the device to be there.
    fn rest(&mut self, to: f64) -> Result<(), String> {
        // iOS's relay leaves the hinge where its last angle put it; a sweep by SpringBoard would fight it.
        let p = if self.platform == Platform::Ios { json!({"angle": to, "continuous": true}) } else { json!({"angle": to}) };
        let told = self.send("fold", p)?;
        // A plain `fold` just before holds its pose for a while, and the relay passes on only an angle that changed.
        if let Some(s) = told["held_s"].as_u64() {
            self.io.sleep_ms(s * 1_000);
            for angle in [if to > OPEN / 2.0 { to - 5.0 } else { to + 5.0 }, to] {
                self.send("fold", json!({"angle": angle, "continuous": true}))?;
            }
        }
        self.at = to;
        Ok(())
    }

    fn go(&mut self, m: &Move) -> Result<(), String> {
        let start = self.io.now_ms();
        for (at, angle) in angles(self.at, m, EVERY_MS) {
            match self.platform {
                Platform::Ios => self.send("fold", json!({"angle": angle, "continuous": true}))?,
                Platform::Android => self.send("console", json!({"command": format!("sensor set hinge-angle0 {angle}")}))?,
            };
            let passed = self.io.now_ms().saturating_sub(start);
            self.io.sleep_ms(at.saturating_sub(passed));
        }
        self.at = m.to;
        if m.rest { self.rest(m.to) } else { Ok(()) }
    }

    /// Brings the app up when it isn't in front, then runs the steps to the first fault.
    fn stress(&mut self, req: &Request) -> Result<Ended, String> {
        self.start()?;
        // The app as it is before anything was done to it: what is wrong here isn't the folds' doing.
        if let Some(f) = self.check()? {
            return Err(format!("{} is already wrong on the open device, before any fold: {}", self.app, f.finding));
        }
        let steps = plan(req.seed, req.cycles);
        let total = steps.len() as u64;
        for step in steps {
            crate::progress::call_step("fold", step.step, total, format!("cycle {} of {}", step.cycle, req.cycles));
            for m in &step.moves {
                if self.io.canceled() {
                    return Ok((step.step - 1, None, true));
                }
                self.go(m)?;
                if m.rest
                    && let Some(fault) = self.check()?
                {
                    return Ok((step.step, Some((step, fault, self.at)), false));
                }
            }
        }
        Ok((total, None, false))
    }

    /// The app in front as it is, on the screen it shows; launched when it isn't.
    fn start(&mut self) -> Result<(), String> {
        self.unlock()?;
        let start = self.io.now_ms();
        let mut launched = false;
        loop {
            let s = self.state()?;
            if let (Some("foreground"), Some(pid)) = (s["state"].as_str(), s["pid"].as_i64()) {
                self.pid = pid;
                return Ok(());
            }
            if !launched {
                self.send("launch", json!({"bundle_id": self.app}))?;
                launched = true;
            }
            if self.io.now_ms().saturating_sub(start) >= LAUNCH_MS {
                return Err(format!("{} was launched, and isn't in front {} s later", self.app, LAUNCH_MS / 1000));
            }
            self.io.sleep_ms(POLL_MS);
        }
    }

    fn state(&mut self) -> Result<Value, String> {
        self.send("app_state", json!({"bundle_id": self.app}))
    }

    /// Takes the lock screen away when closing the device brought it.
    fn unlock(&mut self) -> Result<(), String> {
        if self.platform == Platform::Android {
            let front = self.send("foreground", json!({}))?;
            if front["keyguard_showing"] == true || front["screen_on"] == false {
                self.send("wake_and_unlock", json!({}))?;
            }
        }
        Ok(())
    }

    /// Looks at the app until it is right, or has had its time: the fault that stayed. A process that is gone is
    /// one at once.
    fn check(&mut self) -> Result<Option<Fault>, String> {
        self.checks += 1;
        let start = self.io.now_ms();
        loop {
            self.unlock()?;
            let s = self.state()?;
            let pid = s["pid"].as_i64();
            if pid != Some(self.pid) {
                let finding = match pid {
                    Some(now) => format!("{} ended and was started again (its process was {}, and is {now})", self.app, self.pid),
                    None => format!("{} isn't running any more", self.app),
                };
                return Ok(Some(self.caught(Fault { id: "not_running", finding, evidence: json!({"pid": self.pid, "now": pid}) })));
            }
            let fault = if s["state"] == "foreground" {
                self.look()?
            } else {
                let finding = format!("{} is no longer in front", self.app);
                Some(Fault { id: "not_in_front", finding, evidence: json!({"state": s["state"]}) })
            };
            let Some(fault) = fault else { return Ok(None) };
            if self.io.now_ms().saturating_sub(start) >= SETTLE_MS {
                return Ok(Some(self.caught(fault)));
            }
            self.io.sleep_ms(POLL_MS);
        }
    }

    fn look(&mut self) -> Result<Option<Fault>, String> {
        let screen = self.screen()?;
        let inner = turned(screen, self.open);
        if !inner && self.closed.is_none() {
            self.closed = Some(screen);
        }
        // In between the ends, the device decides which one shows.
        if (self.at == CLOSED && inner) || (self.at == OPEN && !inner) {
            let evidence = json!({"screen": {"width": screen.0, "height": screen.1}, "angle": self.at});
            return Ok(Some(Fault {
                id: "wrong_screen",
                finding: format!("the device still shows its other screen at {}°", self.at),
                evidence,
            }));
        }
        let other = if inner { self.closed } else { Some(self.open) };
        let frame = parsed(&self.io.observe()?)?;
        Ok(layout(&frame, self.app, screen, other).into_iter().next())
    }

    /// Keeps a picture of the fault, while it shows.
    fn caught(&mut self, fault: Fault) -> Fault {
        // A picture that can't be taken is missed, never the fault.
        if let Some(path) = self.picture.clone()
            && path.parent().is_some_and(|d| sim_core::perf::private_dir(d).is_ok())
        {
            self.taken = self.send("screenshot", json!({"path": path.display().to_string()})).is_ok();
        }
        fault
    }

    /// The app's newest crash report, when there is one of this run.
    fn crash(&mut self, start: u64) -> Option<Value> {
        let ran = self.io.now_ms().saturating_sub(start);
        let since = sim_core::device_lease_store::now_ms().saturating_sub(ran);
        let all = self.send("crash_reports", json!({"bundle_id": self.app, "details": true, "wait_ms": REPORT_MS})).ok()?;
        let rows = all.as_array().or_else(|| all["reports"].as_array())?;
        rows.iter().find(|r| r["at"].as_u64().is_none_or(|at| at >= since)).cloned()
    }
}

#[cfg(test)]
#[path = "fold_stress_tests.rs"]
mod tests;
