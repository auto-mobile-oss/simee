//! `tooling_setup_plan` and `tooling_setup` with `platform: android` (#3671): the plan from
//! `sim_core::android_setup` over this host's facts, saved under its token beside Apple's plans, and
//! run step by step. On Windows that is at most one elevated step (one UAC prompt the person
//! approves), the downloads through `tooling_install` (the token is their consent, as for Apple's),
//! and a stop with `needs_restart` that the same token resumes after the restart.

use std::io::Write;
use std::path::Path;
use std::time::SystemTime;

use serde_json::{Value, json};
use sim_core::android_setup::{self as plan_core, Action, Facts, Plan, Request, Step};

use super::setup::{Exec, log, log_path, plans_dir, prune_plans, setup_dir, unix};
use crate::params::str_param;
use crate::progress::{call_canceled, call_step};

/// Whether `p` asks for Android's setup.
pub fn is_android(p: &Value) -> bool {
    str_param(p, "platform") == Some("android")
}

/// The options both methods take: the image, and the token for a run.
pub fn options(p: &Value) -> Result<(Request, Option<String>), String> {
    for key in ["xcode", "runtimes", "select", "try_sudo", "backend", "xip_sha256"] {
        if p.get(key).is_some_and(|v| !v.is_null()) {
            return Err(format!("`{key}` is Apple's: Android's setup takes `api` and `tag`"));
        }
    }
    let api = match p.get("api") {
        None | Some(Value::Null) => plan_core::DEFAULT_API.to_owned(),
        Some(Value::String(a)) => a.trim_start_matches("android-").to_owned(),
        Some(Value::Number(n)) if n.is_u64() => n.to_string(),
        Some(other) => return Err(format!("`api` is an API level such as 36, not {other}")),
    };
    if api.is_empty() || !api.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-') {
        return Err(format!("`api` is an API level such as 36 (or 36.1, 36-ext17), not '{api}'"));
    }
    let tag = str_param(p, "tag").unwrap_or(plan_core::DEFAULT_TAG).to_owned();
    if tag.is_empty() || !tag.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return Err(format!("`tag` is a system image tag such as google_apis, not '{tag}'"));
    }
    Ok((Request { api, tag }, str_param(p, "plan_token").map(str::to_owned)))
}

/// What an Android setup reads and runs on this host.
pub struct AndroidSetupView<'a> {
    pub state: &'a Path,
    pub facts: &'a dyn Fn(&Request) -> Result<Facts, String>,
    /// Runs the elevated script behind one UAC prompt.
    pub elevate: &'a dyn Fn(&str) -> Exec,
    /// `tooling_install` with these parameters (`confirm` already set).
    pub install: &'a dyn Fn(&Value) -> Result<Value, String>,
}

fn step_json(s: &Step) -> Value {
    json!({"id": s.id, "what": s.what, "command": s.command, "elevated": s.elevated, "action": s.action})
}

fn plan_json(p: &Plan, token: &str, f: &Facts) -> Value {
    let mut out = json!({
        "platform": "android",
        "host": {"os": f.os, "arch": f.arch, "abi": f.abi},
        "whpx": f.whpx,
        "steps": p.steps.iter().map(step_json).collect::<Vec<_>>(),
        "prompts": p.prompts(),
        "notes": p.notes,
        "plan_token": token,
    });
    match &p.blocked {
        Some(why) => out["blocked"] = json!(why),
        None if p.steps.is_empty() => out["note"] = json!("nothing to do: the SDK has every package and the hypervisor is ready"),
        None => {
            let prompts = match p.prompts() {
                0 => "no UAC prompt".to_owned(),
                n => format!("{n} UAC prompt{} you approve yourself", if n == 1 { "" } else { "s" }),
            };
            out["consent"] = json!(format!(
                "running this plan runs every step in `steps`, as listed ({prompts}; downloads go through `tooling_install` with this \
                 token as their confirmation): if you agree, call `tooling_setup` with `platform: android`, the same `api` and `tag`, \
                 and `plan_token: \"{token}\"`"
            ));
        }
    }
    out
}

/// Saves the plan's lines under its token, beside Apple's plans and pruned with them.
fn save(state: &Path, token: &str, req: &Request, p: &Plan) {
    let dir = plans_dir(state);
    if sim_core::perf::private_dir(&setup_dir(state)).is_err() || sim_core::perf::private_dir(&dir).is_err() {
        return;
    }
    let saved = json!({"platform": "android", "request": req.canonical(), "lines": p.lines()});
    if let Ok(mut f) = sim_core::perf::private_file().write(true).create(true).truncate(true).open(dir.join(format!("{token}.json"))) {
        let _ = f.write_all(saved.to_string().as_bytes());
    }
    prune_plans(&dir, token, SystemTime::now());
}

/// The reviewed plan's lines, when saved intact for this request.
fn load(state: &Path, token: &str, req: &Request) -> Option<Vec<String>> {
    if !sim_apple_tooling::apple_setup::is_token(token) {
        return None;
    }
    let text = std::fs::read_to_string(plans_dir(state).join(format!("{token}.json"))).ok()?;
    let saved: Value = serde_json::from_str(&text).ok()?;
    let lines: Vec<String> = serde_json::from_value(saved.get("lines")?.clone()).ok()?;
    (plan_core::token(req, &lines) == token).then_some(lines)
}

/// `tooling_setup_plan` with `platform: android`: reads the host and saves the plan; runs nothing.
pub fn plan(v: &AndroidSetupView, req: &Request) -> Result<Value, String> {
    let f = (v.facts)(req)?;
    let p = plan_core::plan(&f, req);
    let token = plan_core::token(req, &p.lines());
    if p.blocked.is_none() && !p.steps.is_empty() {
        save(v.state, &token, req, &p);
    }
    Ok(plan_json(&p, &token, &f))
}

/// What one step's run came to: its result and, when it stops the run, why and the run's status.
fn run_step(v: &AndroidSetupView, s: &Step) -> (Value, Option<(&'static str, String)>) {
    let mut r = json!({"id": s.id, "command": s.command, "status": "done"});
    let stop = match &s.action {
        Action::Restart => Some((
            "needs_restart",
            "restart Windows to start the hypervisor (simee never restarts it), then repeat this call with the same `plan_token`: \
             what is left runs, and what ran is `already_done`"
                .to_owned(),
        )),
        Action::Elevated => match (v.elevate)(plan_core::ELEVATED_SCRIPT) {
            Exec::Done => None,
            Exec::Cancelled => Some(("cancelled", "the call was cancelled".to_owned())),
            Exec::Failed { status, tail } => {
                r["exit"] = json!(status);
                r["output_tail"] = json!(tail);
                if plan_core::declined(&tail) {
                    Some((
                        "declined",
                        "the UAC prompt was declined: nothing changed. Repeat this call with the same `plan_token` and approve it, or run \
                         the step's command in an administrator PowerShell yourself"
                            .to_owned(),
                    ))
                } else {
                    Some(("failed", format!("turning on the Windows Hypervisor Platform failed ({status}): nothing after it was run")))
                }
            }
        },
        Action::Install { params } => {
            let mut params = params.clone();
            params["confirm"] = json!(true);
            match (v.install)(&params) {
                Ok(out) => {
                    let results = out["results"].as_array().cloned().unwrap_or_default();
                    r["install"] = json!(results);
                    let bad: Vec<String> = results
                        .iter()
                        .filter(|i| !matches!(i["status"].as_str(), Some("installed" | "have")))
                        .map(|i| {
                            format!(
                                "{} {}: {}",
                                i["id"].as_str().unwrap_or("?"),
                                i["status"].as_str().unwrap_or("?"),
                                i["reason"].as_str().unwrap_or("")
                            )
                        })
                        .collect();
                    if results.iter().any(|i| i["status"] == "canceled") {
                        Some(("cancelled", "the call was cancelled; a partial download is kept to resume".to_owned()))
                    } else if let Some(i) = results.iter().find(|i| i["status"] == "needs_license") {
                        Some((
                            "needs_license",
                            format!(
                                "{}: read the license, then repeat this call with the same `plan_token` and `accept_android_sdk_license: true` (on the command line, `--accept-android-sdk-license`; or set SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1 where simee runs); simee never accepts it for you",
                                i["reason"].as_str().unwrap_or("the download's license isn't accepted")
                            ),
                        ))
                    } else if bad.is_empty() && !results.is_empty() {
                        None
                    } else {
                        Some(("failed", format!("`{}` didn't install ({}): nothing after it was run", s.command, bad.join("; "))))
                    }
                }
                Err(e) => Some(("failed", format!("`{}` failed ({e}): nothing after it was run", s.command))),
            }
        }
    };
    if let Some((status, why)) = &stop {
        r["status"] = json!(status);
        r["reason"] = json!(why);
    }
    (r, stop)
}

/// `tooling_setup` with `platform: android`: the reviewed plan, run.
pub fn run(v: &AndroidSetupView, req: &Request, token: Option<&str>) -> Result<Value, String> {
    let Some(given) = token else {
        return Err(
            "tooling_setup runs only a reviewed plan: call `tooling_setup_plan` with `platform: android` first, then repeat with its `plan_token`"
                .into(),
        );
    };
    let given = given.trim().to_ascii_lowercase();
    let _lock = super::setup::lock_run(v.state)?;
    let f = (v.facts)(req)?;
    let fresh = plan_core::plan(&f, req);
    let token = plan_core::token(req, &fresh.lines());
    let replanned = |note: String| {
        if fresh.blocked.is_none() && !fresh.steps.is_empty() {
            save(v.state, &token, req, &fresh);
        }
        let mut out = plan_json(&fresh, &token, &f);
        out["status"] = json!("replanned");
        out["executed"] = json!(false);
        out["note"] = json!(note);
        Ok(out)
    };
    if fresh.blocked.is_some() {
        return replanned("the plan is blocked: nothing was run".into());
    }
    let (steps, done_before) = if given == token {
        (fresh.steps.iter().collect::<Vec<_>>(), Vec::new())
    } else {
        let Some(reviewed) = load(v.state, &given, req) else {
            return replanned(
                "that plan isn't known, or the options differ from it: nothing was run. Review this plan, then repeat with its `plan_token`"
                    .into(),
            );
        };
        match plan_core::reconcile(&reviewed, &fresh) {
            Ok(s) => (s, plan_core::already_done(&reviewed, &fresh)),
            Err(new) => {
                return replanned(format!(
                    "the host changed since that plan and it would now run steps it didn't list ({}): nothing was run. Review this plan, then repeat with its `plan_token`",
                    new.join("; ")
                ));
            }
        }
    };
    let mut results: Vec<Value> = done_before.iter().map(|c| json!({"command": c, "status": "already_done"})).collect();
    let total = steps.len() as u64;
    let mut stopped: Option<(&str, String)> = None;
    for (i, s) in steps.iter().enumerate() {
        if stopped.is_some() {
            results.push(json!({"id": s.id, "command": s.command, "status": "not_run"}));
            continue;
        }
        call_step("setup", i as u64, total, s.what.clone());
        let started = unix(SystemTime::now());
        let (r, stop) = if call_canceled() {
            (json!({"id": s.id, "command": s.command, "status": "cancelled"}), Some(("cancelled", "the call was cancelled".to_owned())))
        } else {
            run_step(v, s)
        };
        let mut line = json!({"at": started, "ended": unix(SystemTime::now()), "plan_token": given, "platform": "android", "step": s.id, "command": s.command, "status": r["status"]});
        for key in ["exit", "reason"] {
            if let Some(x) = r.get(key) {
                line[key] = x.clone();
            }
        }
        log(v.state, &line);
        results.push(r);
        stopped = stop;
    }
    let done = results.iter().filter(|r| r["status"] == "done").count();
    let mut out = json!({
        "platform": "android",
        "executed": true,
        "plan_token": given,
        "results": results,
        "done": done,
        "complete": stopped.is_none(),
        "status": stopped.as_ref().map_or("complete", |s| s.0),
        "notes": fresh.notes,
        "log": log_path(v.state),
    });
    if let Some((_, why)) = stopped {
        out["stopped"] = json!(why);
    }
    Ok(out)
}

/// What a `tooling_setup` call with `platform: android` does, for the person confirming it.
pub fn consent(state: Option<&Path>, args: &Value) -> String {
    let token = str_param(args, "plan_token").unwrap_or("?");
    let asked = match options(args) {
        Ok((req, _)) => format!("API {} {}", req.api, req.tag),
        Err(e) => format!("options that don't parse ({e})"),
    };
    let lines = options(args).ok().and_then(|(req, _)| state.and_then(|s| load(s, &token.trim().to_ascii_lowercase(), &req)));
    match lines {
        Some(lines) => format!(
            "run the Android setup plan with token `{token}` on this host ({asked}): {}. Downloads accept no license on your behalf beyond \
             what `tooling_install` does; an elevated step shows a UAC prompt you approve yourself. Nothing runs if the plan changed since",
            lines.iter().map(|l| format!("`{l}`")).collect::<Vec<_>>().join(", then ")
        ),
        None => format!(
            "run the Android setup plan with token `{token}` on this host ({asked}). No plan with that token and these options is saved \
             here: nothing runs unless the host's plan now hashes to that token. Review the plan from `tooling_setup_plan` first"
        ),
    }
}

/// Runs [`plan_core::ELEVATED_SCRIPT`] in an elevated PowerShell behind one UAC prompt, waiting
/// for it: Windows' own `powershell.exe`, by absolute path.
#[cfg(windows)]
pub fn host_elevate(script: &str) -> Exec {
    let root = std::env::var_os("SystemRoot").map_or_else(|| std::path::PathBuf::from(r"C:\Windows"), std::path::PathBuf::from);
    let ps = root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    match std::process::Command::new(&ps).args(plan_core::uac_args(script)).stdin(std::process::Stdio::null()).output() {
        Ok(out) if out.status.success() => Exec::Done,
        Ok(out) => {
            let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            let tail: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
            Exec::Failed { status: out.status.to_string(), tail: tail[tail.len().saturating_sub(6)..].join("\n") }
        }
        Err(e) => Exec::Failed { status: "not started".into(), tail: format!("{}: {e}", ps.display()) },
    }
}

/// Elsewhere no plan has an elevated step.
#[cfg(not(windows))]
pub fn host_elevate(_script: &str) -> Exec {
    Exec::Failed { status: "unsupported".into(), tail: "an elevated step runs only on Windows".into() }
}

#[cfg(test)]
#[path = "android_setup_tests.rs"]
mod tests;
