//! `tooling_setup_plan` and `tooling_setup` (#1357): guided Apple setup. The plan reads the host
//! (Homebrew, xcodes, aria2, each Xcode's license and first-launch state, the runtimes its SDKs are
//! paired with, `xcode-select`) and returns the exact commands that would run, every license they
//! accept by name, and a `plan_token` (`sim_core::apple_setup`, which holds the logic). Running it
//! takes `tooling_setup` with the same options and that token: the token is the one consent for
//! everything in the plan, Homebrew's install and the license included. A changed plan needs a new
//! token; a plan that is a part of the reviewed one (steps done since, by a run that stopped or by
//! the user in their terminal) runs what is left.
//!
//! simee runs the user's own tools and bundles none. A step that needs root runs as `sudo -n`, and
//! when sudo wants a password the run stops and names the command for the user's terminal; an
//! Apple ID sign-in is never simee's: the run stops and says to run `xcodes signin`. Every step
//! and every accepted license (with its version and time) goes to `<state>/tooling/setup.jsonl`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use sim_core::apple_setup::{self as setup, Plan, Probe, Request, Step};

use crate::params::str_param;
use crate::progress::{call_cancelled, call_step};

/// The options both methods take.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    pub request: Request,
    pub plan_token: Option<String>,
}

pub fn options(p: &Value) -> Result<Options, String> {
    match str_param(p, "platform") {
        None | Some("ios") => {}
        Some("android") => {
            return Err("guided setup is Apple's: Android's SDK is provisioned by `emu -provision` (docs/android.md)".into());
        }
        Some(other) => return Err(format!("`platform` is ios, not '{other}'")),
    }
    let xcode = str_param(p, "xcode").map(setup::parse_xcode).transpose()?;
    let runtimes = match p.get("runtimes") {
        None | Some(Value::Null) => vec![sim_core::platform::AppleOs::Ios],
        Some(Value::Array(a)) => {
            let mut out = Vec::new();
            for v in a {
                let os = setup::parse_runtime(v.as_str().ok_or("`runtimes` takes strings")?)?;
                if !out.contains(&os) {
                    out.push(os);
                }
            }
            out
        }
        Some(_) => return Err("`runtimes` is a list: iOS, watchOS, tvOS, visionOS".into()),
    };
    let select = crate::params::opt_bool(p, "select")?.unwrap_or(false);
    Ok(Options { request: Request { xcode, runtimes, select }, plan_token: str_param(p, "plan_token").map(str::to_owned) })
}

/// How one step ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Exec {
    Done,
    /// It exited with `status`; `tail` is the end of what it printed.
    Failed {
        status: String,
        tail: String,
    },
    Cancelled,
}

/// What a setup reads and runs on this host.
pub struct SetupView<'a> {
    pub state: &'a Path,
    pub probe: &'a dyn Fn() -> Result<Probe, String>,
    pub exec: &'a dyn Fn(&Step) -> Exec,
}

fn step_json(s: &Step) -> Value {
    json!({
        "id": s.id,
        "what": s.what,
        "command": s.command(),
        "sudo": s.sudo,
        "installs": s.installs,
        "accepts": s.accepts,
    })
}

pub(super) fn tool_json(name: &str, t: &setup::Tool) -> Value {
    json!({"name": name, "path": t.path, "version": t.version, "for": setup::helper_purpose(name), "found": t.path.is_some()})
}

/// The host as the plan saw it.
pub fn detected(p: &Probe) -> Value {
    json!({
        "helpers": [tool_json("brew", &p.brew), tool_json("xcodes", &p.xcodes), tool_json("aria2c", &p.aria2)],
        "xcodes": p.installed.iter().map(|x| json!({
            "app": x.app,
            "version": x.version.map(|v| format!("{}.{}.{}", v.major, v.minor, v.patch)),
            "build": x.build,
            "license_accepted": x.license_accepted,
            "license_id": x.license_id,
            "first_launch_done": x.first_launch_done,
            "runtimes_ready": match &x.ready {
                Ok(r) => json!(r.iter().map(|os| setup::runtime_name(*os)).collect::<Vec<_>>()),
                Err(e) => json!({"error": e}),
            },
            "simee": x.simee,
            "selected": x.selected,
        })).collect::<Vec<_>>(),
        "xcode_select": p.xcode_select,
        "homebrew_ask": p.homebrew_ask,
    })
}

fn plan_json(p: &Plan, token: &str, probe: &Probe) -> Value {
    let mut out = json!({
        "platform": "ios",
        "detected": detected(probe),
        "target": p.target.as_ref().map(|t| json!({"app": t.app, "installed": t.installed, "why": t.why})),
        "steps": p.steps.iter().map(step_json).collect::<Vec<_>>(),
        "licenses": p.licenses.iter().map(|l| json!({"name": l.name, "covers": l.covers, "license_id": l.license_id, "step": l.step})).collect::<Vec<_>>(),
        "plan_token": token,
        "notes": p.notes,
    });
    if let Some(b) = &p.blocked {
        out["blocked"] = json!(b);
    }
    out["next"] = json!(if p.blocked.is_some() {
        "nothing to run until the plan is unblocked".to_owned()
    } else if p.steps.is_empty() {
        "nothing to do: this Xcode and its runtimes are ready".to_owned()
    } else {
        format!(
            "running this plan runs every command in `steps`, as listed, and accepts every license in `licenses` for you: if you agree, call `tooling_setup` with the same options and `plan_token: \"{token}\"`"
        )
    });
    out
}

/// `<state>/tooling/setup-plans`: each plan's commands under its token.
fn plans_dir(state: &Path) -> PathBuf {
    state.join(super::registry::DIR).join("setup-plans")
}

fn save_plan(state: &Path, token: &str, lines: &[String]) {
    let dir = plans_dir(state);
    if std::fs::create_dir_all(&dir).is_ok() {
        let _ = std::fs::write(dir.join(format!("{token}.json")), json!(lines).to_string());
    }
}

/// The reviewed plan's commands, when saved intact (they hash to the token with these options).
fn load_plan(state: &Path, token: &str, req: &Request) -> Option<Vec<String>> {
    if !setup::is_token(token) {
        return None;
    }
    let text = std::fs::read_to_string(plans_dir(state).join(format!("{}.json", token.trim().to_ascii_lowercase()))).ok()?;
    let lines: Vec<String> = serde_json::from_str(&text).ok()?;
    (setup::token(req, &lines) == token.trim().to_ascii_lowercase()).then_some(lines)
}

/// `<state>/tooling/setup.jsonl`: one line a step run, licenses accepted with their versions.
pub fn log_path(state: &Path) -> PathBuf {
    state.join(super::registry::DIR).join("setup.jsonl")
}

fn log(state: &Path, line: &Value) {
    let path = log_path(state);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{line}");
    }
}

fn unix(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// `tooling_setup_plan`: reads, saves the plan under its token, and changes nothing else.
pub fn plan(v: &SetupView, o: &Options) -> Result<Value, String> {
    let probe = (v.probe)()?;
    let p = setup::plan(&probe, &o.request);
    let lines = p.lines();
    let token = setup::token(&o.request, &lines);
    if p.blocked.is_none() && !p.steps.is_empty() {
        save_plan(v.state, &token, &lines);
    }
    Ok(plan_json(&p, &token, &probe))
}

/// `tooling_setup`: the reviewed plan, run.
pub fn run(v: &SetupView, o: &Options) -> Result<Value, String> {
    let Some(given) = o.plan_token.as_deref() else {
        return Err(
            "tooling_setup runs only a reviewed plan: call `tooling_setup_plan` first, then repeat with its `plan_token` (the one consent for everything it lists)"
                .into(),
        );
    };
    let given = given.trim().to_ascii_lowercase();
    let probe = (v.probe)()?;
    let fresh = setup::plan(&probe, &o.request);
    let lines = fresh.lines();
    let token = setup::token(&o.request, &lines);
    let replanned = |note: String| {
        if fresh.blocked.is_none() && !fresh.steps.is_empty() {
            save_plan(v.state, &token, &lines);
        }
        let mut out = plan_json(&fresh, &token, &probe);
        out["status"] = json!("replanned");
        out["executed"] = json!(false);
        out["note"] = json!(note);
        Ok(out)
    };
    if fresh.blocked.is_some() {
        return replanned("the plan is blocked: nothing was run".into());
    }
    let (steps, done_before): (Vec<&Step>, Vec<String>) = if given == token {
        (fresh.steps.iter().collect(), Vec::new())
    } else {
        let Some(reviewed) = load_plan(v.state, &given, &o.request) else {
            return replanned(
                "that plan isn't known, or the options differ from it: nothing was run. Review this plan, then repeat with its `plan_token`"
                    .into(),
            );
        };
        match setup::reconcile(&reviewed, &fresh) {
            Ok(s) => (s, setup::already_done(&reviewed, &fresh)),
            Err(new) => {
                return replanned(format!(
                    "the host changed since that plan and it would now run commands it didn't list ({}): nothing was run. Review this plan, then repeat with its `plan_token`",
                    new.join("; ")
                ));
            }
        }
    };
    let mut results: Vec<Value> = done_before.iter().map(|c| json!({"command": c, "status": "already_done"})).collect();
    let mut accepted = Vec::new();
    let total = steps.len() as u64;
    let mut stopped = None;
    for (i, s) in steps.iter().enumerate() {
        let entry = |status: &str| json!({"id": s.id, "command": s.command(), "status": status});
        if stopped.is_some() {
            results.push(entry("not_run"));
            continue;
        }
        call_step("setup", i as u64, total, s.what.clone());
        let started = unix(SystemTime::now());
        // A cancelled call starts nothing more.
        let outcome = if call_cancelled() { Exec::Cancelled } else { (v.exec)(s) };
        let mut r = entry("done");
        match &outcome {
            Exec::Done => {}
            Exec::Cancelled => {
                r["status"] = json!("cancelled");
                stopped = Some("cancelled".to_owned());
            }
            Exec::Failed { status, tail } => {
                r["exit"] = json!(status);
                r["output_tail"] = json!(tail);
                let (st, why) = if s.sudo && setup::sudo_needs_password(tail) {
                    (
                        "needs_terminal",
                        format!(
                            "sudo needs your password: run `{}` in your terminal, then repeat this call with the same `plan_token`",
                            s.command()
                        ),
                    )
                } else if s.id == "xcode_install" && setup::needs_sign_in(tail) {
                    (
                        "needs_sign_in",
                        "xcodes needs an Apple ID session: run `xcodes signin` in your own terminal (simee never reads, stores or types your Apple ID or password), then repeat this call with the same `plan_token`".to_owned(),
                    )
                } else if s.terminal {
                    (
                        "needs_terminal",
                        format!("it failed here: run `{}` in your terminal, then repeat this call with the same `plan_token`", s.command()),
                    )
                } else {
                    ("failed", format!("`{}` failed ({status}): nothing after it was run", s.command()))
                };
                r["status"] = json!(st);
                r["reason"] = json!(why);
                stopped = Some(why);
            }
        }
        log(
            v.state,
            &json!({"at": started, "ended": unix(SystemTime::now()), "plan_token": given, "step": s.id, "command": s.command(), "status": r["status"]}),
        );
        if outcome == Exec::Done
            && let Some(name) = &s.accepts
        {
            // Its version now: the Xcode may have been installed by this run.
            let target = fresh.target.as_ref().map(|t| t.app.clone()).unwrap_or_default();
            let now = (v.probe)().ok();
            let x = now.as_ref().and_then(|p| p.installed.iter().find(|x| x.app == target));
            let lic = json!({
                "name": name,
                "license_id": x.and_then(|x| x.license_id.clone()),
                "xcode": target,
                "version": x.and_then(|x| x.version).map(|v| format!("{}.{}.{}", v.major, v.minor, v.patch)),
                "build": x.and_then(|x| x.build.clone()),
                "accepted_at": unix(SystemTime::now()),
            });
            log(v.state, &json!({"at": unix(SystemTime::now()), "plan_token": given, "license_accepted": lic}));
            accepted.push(lic);
        }
        results.push(r);
    }
    let done = results.iter().filter(|r| r["status"] == "done").count();
    let mut out = json!({
        "platform": "ios",
        "executed": true,
        "plan_token": given,
        "results": results,
        "done": done,
        "licenses_accepted": accepted,
        "complete": stopped.is_none(),
        "log": log_path(v.state),
    });
    if let Some(why) = stopped {
        out["stopped"] = json!(why);
    }
    Ok(out)
}

#[cfg(test)]
#[path = "setup_tests.rs"]
mod tests;
