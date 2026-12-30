//! `tooling_setup_plan` and `tooling_setup` (#1357): guided Apple setup. The plan reads the host
//! (each Xcode's license and first-launch state, the runtimes its SDKs are paired with, xcodes,
//! `xcode-select`) and returns the exact commands that would run, every license they
//! accept by name, and a `plan_token` (`sim_apple_tooling::apple_setup`, which holds the logic). Running it
//! takes `tooling_setup` with the same options and that token: the token is the one consent for
//! everything in the plan, the download and the license included. A changed plan needs a new
//! token; a plan that is a part of the reviewed one (steps done since, by a run that stopped or by
//! the user in their terminal) runs what is left.
//!
//! An Xcode that isn't installed comes through the user's browser (`xcode_get`, #3662): that step runs in
//! this process, and a download that takes longer than its wait ends the run with `needs_download`, which the
//! same call continues. A step that needs root runs as `sudo -n`, and
//! when sudo wants a password the run stops and names the command for the user's terminal. A user
//! who can't use sudo (#6016) never tries it: the run stops with `needs_admin` and saves
//! `xcode-prepare.sh`, the script an administrator runs once, and the same call then goes on; a plan that
//! would first download an Xcode such a user can't finish is blocked. An
//! Apple sign-in is never simee's: it is on Apple's page, or in `xcodes signin`.
//!
//! What it keeps, in `<state>/tooling/setup/` (0700): `plans/<token>.json` (each plan's commands,
//! target and licenses under its token, saved by `tooling_setup_plan`; the newest 20, none older
//! than a day), `log.jsonl` (0600: every step run, with a failed step's exit and reason, and every
//! accepted license with its version and time) and `run.lock` (held for a run: one at a time).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use sim_apple_tooling::apple_setup::{self as setup, Plan, Probe, Request, Step};
use sim_apple_tooling::project_xcode::Digest;
use sim_apple_tooling::xcode_releases::Release;
use sim_apple_tooling::xcode_remove::Installed;
use sim_apple_tooling::{xcode_download, xcode_install, xcode_prepare};
use sim_core::backend::Requested;
use sim_core::support::Version;

use crate::params::str_param;
use crate::progress::{call_canceled, call_step};

/// The options both methods take.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    pub request: Request,
    pub plan_token: Option<String>,
    /// Try `sudo -n` for a user who seems to have none: an administrator gave them a rule, which
    /// only root can read (#6016).
    pub try_sudo: bool,
}

pub fn options(p: &Value) -> Result<Options, String> {
    match str_param(p, "platform") {
        None | Some("ios") => {}
        // `tooling.rs` sends Android's to `android_setup`.
        Some("android") => return Err("`platform: android` is Android's setup (`android_setup::options`)".into()),
        Some(other) => return Err(format!("`platform` is ios or android, not '{other}'")),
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
    let backend = Requested::parse(str_param(p, "backend"))?;
    let sha256 = str_param(p, "xip_sha256").map(xcode_install::parse_sha256).transpose()?;
    if sha256.is_some() && xcode.is_none() {
        return Err("`xip_sha256` is of one release's .xip: name the release with `xcode`".into());
    }
    Ok(Options {
        request: Request { xcode, runtimes, select, backend, sha256, project_sha256: None },
        plan_token: str_param(p, "plan_token").map(str::to_owned),
        try_sudo: crate::params::opt_bool(p, "try_sudo")?.unwrap_or(false),
    })
}

/// Gives `req` the digest the working directory's `project` has for the Xcode it names, by the rules of
/// `tooling_xcode {action: install}`. One that is `installed` needs no `.xip`, so nothing about its digest stops a plan.
pub(crate) fn pin_to_project(
    req: &mut Request,
    project: &dyn Fn(Version) -> Digest,
    installed: &dyn Fn() -> Vec<Installed>,
) -> Result<(), String> {
    let Some(version) = req.xcode else { return Ok(()) };
    match super::xcode_install::digest(version, req.sha256.clone(), project(version)) {
        Ok((sha256, Some(_))) => req.project_sha256 = sha256,
        Ok((_, None)) => {}
        Err(_) if installed().iter().any(|i| i.version == Some(version)) => {}
        Err(why) => return Err(why),
    }
    Ok(())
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
    /// The releases Apple has published.
    pub releases: &'a dyn Fn() -> Result<Vec<Release>, String>,
    /// `tooling_xcode {action: install}` with neither `xip` nor `from`: its answer.
    pub get: &'a dyn Fn(&setup::Get) -> Result<Value, String>,
}

/// `named`: with its command. A step this user leaves to an administrator is only described: root runs
/// it through the script, which checks the Xcode first.
fn step_json(s: &Step, named: bool) -> Value {
    let mut out = json!({
        "id": s.id,
        "what": s.what,
        "sudo": s.sudo,
        "installs": s.installs,
        "accepts": s.accepts,
    });
    if named {
        out["command"] = json!(s.command());
    }
    if let Some(g) = &s.get {
        out["download"] = json!({"url": g.download.url(), "file": g.download.file(), "requires_macos": g.download.requires});
    }
    out
}

/// Whether `s` is left to an administrator: it needs root, and this user can't use sudo.
fn for_admin(s: &Step, probe: &Probe, try_sudo: bool) -> bool {
    s.sudo && !try_sudo && probe.can_sudo == Some(false)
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
            "needs_root": x.needs_root(),
            "runtimes_ready": match &x.ready {
                Ok(r) => json!(r.iter().map(|os| setup::runtime_name(*os)).collect::<Vec<_>>()),
                Err(e) => json!({"error": e}),
            },
            "simee": x.simee,
            "selected": x.selected,
        })).collect::<Vec<_>>(),
        "xcode_select": p.xcode_select,
        "homebrew_ask": p.homebrew_ask,
        "can_sudo": p.can_sudo,
    })
}

fn plan_json(p: &Plan, token: &str, probe: &Probe, try_sudo: bool) -> Value {
    let left = p.steps.iter().any(|s| for_admin(s, probe, try_sudo));
    let elsewhere = p.target.as_ref().filter(|_| left).and_then(|t| xcode_prepare::elsewhere(&t.app));
    let notes: Vec<&String> = p.notes.iter().chain(&elsewhere).collect();
    let mut out = json!({
        "platform": "ios",
        "detected": detected(probe),
        "target": p.target.as_ref().map(|t| json!({"app": t.app, "installed": t.installed, "why": t.why})),
        "steps": p.steps.iter().map(|s| step_json(s, !for_admin(s, probe, try_sudo))).collect::<Vec<_>>(),
        "licenses": p.licenses.iter().map(|l| json!({"name": l.name, "covers": l.covers, "license_id": l.license_id, "step": l.step})).collect::<Vec<_>>(),
        "plan_token": token,
        "notes": notes,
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

/// `<state>/tooling/setup`: everything guided setup keeps, this user's alone (0700).
pub fn setup_dir(state: &Path) -> PathBuf {
    state.join(super::registry::DIR).join("setup")
}

/// `<state>/tooling/setup/plans`: each plan under its token.
pub(super) fn plans_dir(state: &Path) -> PathBuf {
    setup_dir(state).join("plans")
}

/// How many saved plans are kept, and for how long: a token older than that is planned again.
const PLANS_KEPT: usize = 20;
const PLAN_AGE: Duration = Duration::from_secs(24 * 3600);

/// Saves the plan under its token (what a run checks the token against, and what a confirmation
/// names), then prunes the saved plans to the newest [`PLANS_KEPT`], none older than [`PLAN_AGE`].
fn save_plan(state: &Path, token: &str, req: &Request, p: &Plan) {
    let dir = plans_dir(state);
    if sim_core::perf::private_dir(&setup_dir(state)).is_err() || sim_core::perf::private_dir(&dir).is_err() {
        return;
    }
    let saved = json!({
        "request": req.canonical(),
        "xcode": req.xcode.map(|v| format!("{}.{}.{}", v.major, v.minor, v.patch)),
        "runtimes": req.runtimes.iter().map(|os| setup::runtime_name(*os)).collect::<Vec<_>>(),
        "select": req.select,
        "target": p.target.as_ref().map(|t| t.app.clone()),
        "lines": p.lines(),
        "opens": p.steps.iter().find_map(|s| s.get.as_ref()).map(|g| g.download.url()),
        "licenses": p.licenses.iter().map(|l| json!({"name": l.name, "license_id": l.license_id, "covers": l.covers})).collect::<Vec<_>>(),
    });
    let path = dir.join(format!("{token}.json"));
    if let Ok(mut f) = sim_core::perf::private_file().write(true).create(true).truncate(true).open(&path) {
        let _ = f.write_all(saved.to_string().as_bytes());
    }
    prune_plans(&dir, token, SystemTime::now());
}

/// Drops saved plans older than [`PLAN_AGE`] and all but the newest [`PLANS_KEPT`]; `keep` stays.
pub(super) fn prune_plans(dir: &Path, keep: &str, now: SystemTime) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let keep = format!("{keep}.json");
    let mut plans: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(|n| n.ends_with(".json") && n != keep))
        .map(|e| (e.metadata().and_then(|m| m.modified()).unwrap_or(UNIX_EPOCH), e.path()))
        .collect();
    plans.sort_by_key(|p| std::cmp::Reverse(p.0));
    for (i, (at, path)) in plans.iter().enumerate() {
        // `keep` is one of the newest.
        let old = now.duration_since(*at).is_ok_and(|age| age > PLAN_AGE);
        if old || i >= PLANS_KEPT - 1 {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// The saved plan of `token`, when there is one.
fn saved_plan(state: &Path, token: &str) -> Option<Value> {
    if !setup::is_token(token) {
        return None;
    }
    let text = std::fs::read_to_string(plans_dir(state).join(format!("{}.json", token.trim().to_ascii_lowercase()))).ok()?;
    serde_json::from_str(&text).ok()
}

/// The reviewed plan's commands, when saved intact (they hash to the token with these options).
fn load_plan(state: &Path, token: &str, req: &Request) -> Option<Vec<String>> {
    let lines: Vec<String> = serde_json::from_value(saved_plan(state, token)?.get("lines")?.clone()).ok()?;
    (setup::token(req, &lines) == token.trim().to_ascii_lowercase()).then_some(lines)
}

/// What a `tooling_setup` call with `args` would do, for a person confirming it: the Xcode, the
/// runtimes and `xcode-select` asked for, and from the plan saved under its token the target, the
/// number of steps and every license it accepts. A token with no saved plan is said so.
pub fn consent(state: Option<&Path>, args: &Value) -> String {
    let token = str_param(args, "plan_token").unwrap_or("?");
    let asked = match options(args) {
        Ok(o) => format!(
            "Xcode {}, the {} runtime{}, xcode-select {}",
            o.request.xcode.map_or_else(
                || "(the one simee uses, or the newest installed)".to_owned(),
                |v| format!("{}.{}.{}", v.major, v.minor, v.patch)
            ),
            o.request.runtimes.iter().map(|os| setup::runtime_name(*os)).collect::<Vec<_>>().join(", "),
            if o.request.runtimes.len() == 1 { "" } else { "s" },
            if o.request.select { "pointed at it" } else { "left as it is" }
        ),
        Err(e) => format!("options that don't parse ({e})"),
    };
    let saved = state.and_then(|s| saved_plan(s, token)).filter(|p| options(args).is_ok_and(|o| p["request"] == o.request.canonical()));
    let Some(p) = saved else {
        return format!(
            "run the Apple setup plan with token `{token}` on this Mac ({asked}). No plan with that token and these options is saved here, \
             so the commands can't be listed: nothing runs unless the host's plan now hashes to that token, and then every command it \
             lists runs (it may open Apple's download page in your browser, install an Xcode and simulator runtimes, and run `sudo xcodebuild -license \
             accept`) and YOU ACCEPT the {} and any other license it names. Review the plan from `tooling_setup_plan` first",
            setup::XCODE_LICENSE
        );
    };
    let steps = p["lines"].as_array().map_or(0, Vec::len);
    let opens = p["opens"].as_str().map_or(String::new(), |url| {
        format!(" It opens {url} in your browser, where you sign in to Apple yourself, and installs the Xcode you download there.")
    });
    let licenses: Vec<String> = p["licenses"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|l| {
            let version = l["license_id"].as_str().map_or(String::new(), |v| format!(" ({v})"));
            format!("the {}{version} for {}", l["name"].as_str().unwrap_or("?"), l["covers"].as_str().unwrap_or("?"))
        })
        .collect();
    let accepts = if licenses.is_empty() { "it accepts no license".to_owned() } else { format!("YOU ACCEPT {}", licenses.join("; and ")) };
    format!(
        "run the Apple setup plan with token `{token}` on this Mac ({asked}; target {}): its {steps} command{} run{} as \
         `tooling_setup_plan` listed them, without further prompts, and {accepts}.{opens} Nothing runs if the plan changed since",
        p["target"].as_str().unwrap_or("?"),
        if steps == 1 { "" } else { "s" },
        if steps == 1 { "s" } else { "" },
    )
}

/// `<state>/tooling/setup/log.jsonl`: one line a step run, licenses accepted with their versions.
pub fn log_path(state: &Path) -> PathBuf {
    setup_dir(state).join("log.jsonl")
}

/// Appends `line` to the log, which only this user can read (0600, in a 0700 directory).
pub(super) fn log(state: &Path, line: &Value) {
    if sim_core::perf::private_dir(&setup_dir(state)).is_err() {
        return;
    }
    if let Ok(mut f) = sim_core::perf::private_file().create(true).append(true).open(log_path(state)) {
        let _ = writeln!(f, "{line}");
    }
}

/// `<state>/tooling/setup/run.lock`, held for a run.
pub fn lock_path(state: &Path) -> PathBuf {
    setup_dir(state).join("run.lock")
}

/// Takes the run lock (an OS file lock, unlocked explicitly when the guard drops), or says who holds it.
pub(super) fn lock_run(state: &Path) -> Result<sim_core::hostfs::Unlocking, String> {
    let path = lock_path(state);
    sim_core::perf::private_dir(&setup_dir(state)).map_err(|e| format!("{}: {e}", setup_dir(state).display()))?;
    let f = sim_core::perf::private_file()
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    // A lock just let go can still read as held for a moment: a child another thread forked holds
    // a copy of the descriptor until it execs. Wait that out briefly before calling it a second run.
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
    let mut taken = f.try_lock();
    while matches!(taken, Err(std::fs::TryLockError::WouldBlock)) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
        taken = f.try_lock();
    }
    match taken {
        Ok(()) => {
            #[cfg(unix)]
            if let Some((pid, group)) = recorded_group(&std::fs::read_to_string(&path).unwrap_or_default()).filter(|(_, g)| group_alive(*g))
            {
                return Err(format!(
                    "a step of an earlier `tooling_setup` run (simee pid {pid}) is still running in process group {group}: nothing was run. \
                     Check it with `ps -g {group}`, stop it with `kill -TERM -- -{group}` (`kill -KILL -- -{group}` if it stays), then repeat this call"
                ));
            }
            Ok(sim_core::hostfs::Unlocking(f))
        }
        Err(std::fs::TryLockError::WouldBlock) => Err(format!(
            "another `tooling_setup` run is in progress on this host (it holds {}): nothing was run. Wait for it to finish or cancel it, then repeat this call",
            path.display()
        )),
        Err(std::fs::TryLockError::Error(e)) => Err(format!("{}: {e}", path.display())),
    }
}

pub(super) fn unix(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The host as `v` reads it, with where Apple has the Xcode asked for when it has to come through the browser.
fn probe(v: &SetupView, req: &Request) -> Result<Probe, String> {
    let mut p = (v.probe)()?;
    if let Some(want) = req.xcode.filter(|w| req.backend != Requested::Stock && !p.installed.iter().any(|x| x.version == Some(*w))) {
        p.download = Some((v.releases)().and_then(|r| xcode_download::find(&r, want, p.arm64)));
    }
    Ok(p)
}

/// The plan for `o` on this host, blocked before a download this user can't finish.
fn planned(probe: &Probe, o: &Options) -> Plan {
    let mut p = setup::plan(probe, &o.request);
    if !o.try_sudo {
        setup::stop_without_admin(&mut p, probe);
    }
    p
}

/// `tooling_setup_plan`: reads the host and saves the plan under its token (pruning old plans);
/// it installs, accepts and runs nothing.
pub fn plan(v: &SetupView, o: &Options) -> Result<Value, String> {
    let probe = probe(v, &o.request)?;
    let p = planned(&probe, o);
    let token = setup::token(&o.request, &p.lines());
    if p.blocked.is_none() && !p.steps.is_empty() {
        save_plan(v.state, &token, &o.request, &p);
    }
    Ok(plan_json(&p, &token, &probe, o.try_sudo))
}

/// Makes the directory `xcode_install` installs into: `xcodes` refuses one that isn't there (#5612).
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn make_directory(s: &Step) -> Result<(), String> {
    let Some(dir) = (s.id == "xcode_install").then(|| s.argv.iter().skip_while(|a| *a != "--directory").nth(1)).flatten() else {
        return Ok(());
    };
    std::fs::create_dir_all(dir).map_err(|e| format!("can't make the directory {dir}: {e}"))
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
    // One run at a time: two would race the same installs and the same license.
    let _lock = lock_run(v.state)?;
    #[cfg(unix)]
    let _record = Record::start(&_lock);
    let probe = probe(v, &o.request)?;
    let fresh = planned(&probe, o);
    let token = setup::token(&o.request, &fresh.lines());
    let replanned = |note: String| {
        if fresh.blocked.is_none() && !fresh.steps.is_empty() {
            save_plan(v.state, &token, &o.request, &fresh);
        }
        let mut out = plan_json(&fresh, &token, &probe, o.try_sudo);
        out["status"] = json!("replanned");
        out["executed"] = json!(false);
        out["note"] = json!(note);
        Ok(out)
    };
    if let Some(why) = &fresh.blocked {
        return replanned(format!("the plan is blocked, so nothing was run: {why}"));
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
                let new: Vec<&str> = fresh.steps.iter().filter(|s| new.contains(&s.line())).map(|s| s.what.as_str()).collect();
                return replanned(format!(
                    "the host changed since that plan and it would now take steps it didn't list ({}): nothing was run. Review this plan, then repeat with its `plan_token`",
                    new.join("; ")
                ));
            }
        }
    };
    let mut results: Vec<Value> = done_before.iter().map(|c| json!({"command": c, "status": "already_done"})).collect();
    let mut accepted = Vec::new();
    let total = steps.len() as u64;
    let mut stopped = None;
    let mut needs_admin = None;
    let mut needs_download = None;
    for (i, s) in steps.iter().enumerate() {
        let entry = |status: &str| json!({"id": s.id, "command": s.command(), "status": status});
        // One that didn't run says what it is, not a command to type.
        let described = |status: &str| json!({"id": s.id, "what": s.what, "status": status});
        if stopped.is_some() {
            results.push(described("not_run"));
            continue;
        }
        if for_admin(s, &probe, o.try_sudo) {
            // Never tried: this user's sudo could only refuse, and be logged as an incident.
            let (admin, how) = admin_script(v, fresh.target.as_ref().map(|t| t.app.as_str()).unwrap_or_default(), o.request.select)?;
            let why = format!(
                "this step needs root and this user can't use sudo (not root, not in the admin group). {how}. If a sudo rule lets this user run it, repeat with `try_sudo: true` (`--try-sudo`)"
            );
            let mut r = described("needs_admin");
            r["reason"] = json!(why);
            log(
                v.state,
                &json!({"at": unix(SystemTime::now()), "plan_token": given, "step": s.id, "what": s.what, "status": "needs_admin", "reason": why}),
            );
            results.push(r);
            needs_admin = Some(admin);
            stopped = Some(why);
            continue;
        }
        call_step("setup", i as u64, total, s.what.clone());
        let started = unix(SystemTime::now());
        // A cancelled call starts nothing more.
        let mut r = entry("done");
        let outcome = match &s.get {
            _ if call_canceled() => Exec::Cancelled,
            None => (v.exec)(s),
            Some(g) => match (v.get)(g) {
                Ok(got) if got["status"] == "needs_download" => {
                    let why = format!("{} The same `plan_token` goes on.", got["next"].as_str().unwrap_or("the .xip isn't there yet."));
                    r["status"] = json!("needs_download");
                    r["reason"] = json!(why);
                    stopped = Some(why);
                    needs_download = Some(got);
                    Exec::Done
                }
                Ok(got) => {
                    if let Some(note) = got["note"].as_str() {
                        r["note"] = json!(note);
                    }
                    Exec::Done
                }
                Err(_) if call_canceled() => Exec::Cancelled,
                Err(e) => Exec::Failed { status: "not installed".into(), tail: e },
            },
        };
        match &outcome {
            Exec::Done => {}
            Exec::Cancelled => {
                r["status"] = json!("cancelled");
                r["reason"] = json!(if s.get.is_some() {
                    "the call was cancelled: a download your browser began goes on, and the same call finds it"
                } else {
                    "the call was cancelled: the step's process group got SIGINT, then SIGTERM, then SIGKILL"
                });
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
                } else if s.id == "xcode_install" && s.get.is_none() && setup::needs_sign_in(tail) {
                    (
                        "needs_sign_in",
                        "xcodes needs an Apple Account session: run `xcodes signin` in your own terminal (simee never reads, stores or types your account or password), then repeat this call with the same `plan_token`".to_owned(),
                    )
                } else if s.terminal {
                    (
                        "needs_terminal",
                        format!("it failed here: run `{}` in your terminal, then repeat this call with the same `plan_token`", s.command()),
                    )
                } else if s.get.is_some() {
                    ("failed", format!("{tail}: nothing after it was run"))
                } else {
                    ("failed", format!("`{}` failed ({status}): nothing after it was run", s.command()))
                };
                r["status"] = json!(st);
                r["reason"] = json!(why);
                stopped = Some(why);
            }
        }
        let mut line = json!({"at": started, "ended": unix(SystemTime::now()), "plan_token": given, "step": s.id, "command": s.command(), "status": r["status"]});
        for key in ["exit", "reason"] {
            if let Some(x) = r.get(key) {
                line[key] = x.clone();
            }
        }
        log(v.state, &line);
        if outcome == Exec::Done
            && stopped.is_none()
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
    if let Some(admin) = needs_admin {
        out["status"] = json!("needs_admin");
        out["needs_admin"] = admin;
    }
    if let Some(got) = needs_download {
        out["status"] = json!("needs_download");
        out["needs_download"] = got;
    }
    Ok(out)
}

/// Saves the administrator's script for `app` (#6016) and says how to run it; no script for an Xcode
/// that one would refuse for where it is. The Xcode is read again:
/// this run may have installed it.
fn admin_script(v: &SetupView, app: &str, select: bool) -> Result<(Value, String), String> {
    let now = (v.probe)()?;
    if let Some(why) = xcode_prepare::elsewhere(app) {
        return Ok((
            json!({"script": null, "copy": null, "read": null, "run": null, "xcode": app, "license": {"name": setup::XCODE_LICENSE, "license_id": null}}),
            format!("{why}, and this call is repeated"),
        ));
    }
    let license_id = now.installed.iter().find(|x| x.app == app).and_then(|x| x.license_id.clone());
    let path = setup_dir(v.state).join(xcode_prepare::FILE);
    let text = xcode_prepare::script(app, license_id.as_deref(), select);
    // Renamed into place: a script being read is never changed under its reader.
    sim_core::perf::private_dir(&setup_dir(v.state))
        .and_then(|()| sim_core::perf::replace_file(&path, text.as_bytes()))
        .map_err(|e| format!("saving the administrator's script {}: {e}", path.display()))?;
    let h = xcode_prepare::hand_over(&path.display().to_string());
    let how = format!(
        "Once, an administrator copies the script with `{}`, reads that copy with `{}` and runs it with `{}`; then repeat this call with the same `plan_token`{}",
        h.copy,
        h.read,
        h.run,
        if h.copy.contains(&format!(" {} ", xcode_prepare::PLACEHOLDER)) {
            " (FILE is `needs_admin.script`, whose path isn't one to paste)"
        } else {
            ""
        }
    );
    let admin = json!({
        "script": path,
        "copy": h.copy,
        "read": h.read,
        "run": h.run,
        "xcode": app,
        "license": {"name": setup::XCODE_LICENSE, "license_id": license_id},
    });
    Ok((admin, how))
}

/// `tooling_xcode {prepare: "plan"}` (#6016): the privileged steps left for the Xcode `req` names (else
/// the one simee uses), and the script that takes them. It reads only.
pub fn prepare(probe: &Probe, req: &Request) -> Result<Value, String> {
    if let Some(v) = req.xcode
        && !probe.installed.iter().any(|x| x.version == Some(v))
    {
        return Err(format!("Xcode {v} isn't installed: install it first (`simee tooling setup`), then prepare it"));
    }
    let p = setup::plan(probe, req);
    if let Some(b) = p.blocked {
        return Err(b);
    }
    let target = p.target.ok_or("no Xcode to prepare")?;
    let Some(x) = probe.installed.iter().find(|x| x.app == target.app) else {
        return Err(format!("{}: install it first (`simee tooling setup`), then prepare it", target.why));
    };
    // What each does, not its command: root runs them through the script, which checks the app first.
    let steps: Vec<Value> = p.steps.iter().filter(|s| s.sudo).map(|s| json!({"id": s.id, "what": s.what})).collect();
    let done = steps.is_empty();
    let elsewhere = xcode_prepare::elsewhere(&x.app);
    Ok(json!({
        "prepare": "plan",
        "app": x.app,
        "version": x.version.map(|v| v.to_string()),
        "build": x.build,
        "why": target.why,
        "license": {"name": setup::XCODE_LICENSE, "license_id": x.license_id, "accepted": x.license_accepted,
                    "text": format!("{}/Contents/Resources/License.rtf", x.app)},
        "first_launch_done": x.first_launch_done,
        "needs_root": x.needs_root(),
        "can_sudo": probe.can_sudo,
        "steps": steps,
        "script": elsewhere.is_none().then(|| xcode_prepare::script(&x.app, x.license_id.as_deref(), req.select)),
        "accept_flag": xcode_prepare::ACCEPT,
        "next": if done {
            "nothing needs root: the script would change nothing".to_owned()
        } else if let Some(why) = elsewhere {
            why
        } else {
            let h = xcode_prepare::hand_over(xcode_prepare::PLACEHOLDER);
            format!(
                "save `script` as FILE; an administrator copies it with `{}`, reads that copy with `{}` and runs it with `{}`",
                h.copy, h.read, h.run
            )
        },
    }))
}

/// How long a cancelled step's process group gets after SIGINT, and again after SIGTERM, before
/// SIGKILL.
#[cfg(target_os = "macos")]
pub const CANCEL_GRACE: Duration = Duration::from_secs(5);

/// Runs one step's `cmd` in its own process group with nothing on stdin, until it ends or
/// `cancelled` says so; its last printed line is the call's progress. Cancelled, the whole group
/// (sudo and what it runs, xcodes and its aria2c and unxip children) gets SIGINT, then SIGTERM after
/// `grace`, then SIGKILL after `grace` again, so a tool can clean up and no child outlives the run.
/// sudo relays SIGINT and SIGTERM to the root command it started, which simee can't signal itself.
#[cfg(unix)]
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn run_command(cmd: std::process::Command, id: &str, cancelled: &dyn Fn() -> bool, grace: Duration) -> Exec {
    run_command_said(cmd, id, cancelled, grace).0
}

/// [`run_command`], with the end of what the command printed (both streams, at least the last 4 KB of it).
#[cfg(unix)]
pub(crate) fn run_command_said(mut cmd: std::process::Command, id: &str, cancelled: &dyn Fn() -> bool, grace: Duration) -> (Exec, String) {
    use std::io::Read;
    use std::process::Stdio;
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Instant;

    use sim_core::hostfs::CommandExt;

    cmd.process_group(0).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return (Exec::Failed { status: "not started".into(), tail: e.to_string() }, String::new()),
    };
    // Its group is on record until the step ends: a hard exit signals it, a later run sees it.
    let _active = ActiveGroup::start(i32::try_from(child.id()).unwrap_or(0));
    // The end of what it prints (both streams), and its last line.
    let tail = Arc::new(Mutex::new(String::new()));
    let pump = |r: Option<Box<dyn Read + Send>>| {
        let tail = Arc::clone(&tail);
        std::thread::spawn(move || {
            let Some(mut r) = r else { return };
            let mut buf = [0u8; 4096];
            while let Ok(n) = r.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let mut t = tail.lock().unwrap_or_else(PoisonError::into_inner);
                t.push_str(&String::from_utf8_lossy(&buf[..n]));
                if t.len() > 8192 {
                    let cut = t.len() - 4096;
                    let cut = (cut..t.len()).find(|i| t.is_char_boundary(*i)).unwrap_or(t.len());
                    t.drain(..cut);
                }
            }
        })
    };
    let readers = [
        pump(child.stdout.take().map(|o| Box::new(o) as Box<dyn Read + Send>)),
        pump(child.stderr.take().map(|o| Box::new(o) as Box<dyn Read + Send>)),
    ];
    let mut last = String::new();
    let mut told = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if cancelled() => {
                stop_group(&mut child, grace);
                return (Exec::Cancelled, String::new());
            }
            Ok(None) => {
                std::thread::sleep(Duration::from_millis(100));
                if told.elapsed() >= Duration::from_secs(2) {
                    let line = {
                        let t = tail.lock().unwrap_or_else(PoisonError::into_inner);
                        t.rsplit(['\n', '\r']).map(str::trim).find(|l| !l.is_empty()).unwrap_or_default().to_owned()
                    };
                    if line != last {
                        crate::progress::call_progress(&format!("{id}: {line}"));
                        last = line;
                    }
                    told = Instant::now();
                }
            }
            Err(e) => {
                stop_group(&mut child, grace);
                return (Exec::Failed { status: "lost".into(), tail: e.to_string() }, String::new());
            }
        }
    };
    for r in readers {
        let _ = r.join();
    }
    let tail = tail.lock().unwrap_or_else(PoisonError::into_inner).clone();
    (if status.success() { Exec::Done } else { Exec::Failed { status: status.to_string(), tail: tail.clone() } }, tail)
}

/// The process group of the step running now (0 while none): what a hard exit signals, since each
/// step is in a group of its own that a terminal's Ctrl-C doesn't reach.
#[cfg(unix)]
static ACTIVE_PGID: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

#[cfg(unix)]
thread_local! {
    /// The locked `run.lock` of the run on this thread: where a step's group is recorded.
    static RECORD: std::cell::RefCell<Option<std::fs::File>> = const { std::cell::RefCell::new(None) };
}

/// The run's claim on `run.lock`'s contents: dropped, it empties them.
#[cfg(unix)]
struct Record;

#[cfg(unix)]
impl Record {
    fn start(lock: &std::fs::File) -> Record {
        RECORD.with(|r| *r.borrow_mut() = lock.try_clone().ok());
        Record
    }
}

#[cfg(unix)]
impl Drop for Record {
    fn drop(&mut self) {
        write_record("");
        RECORD.with(|r| *r.borrow_mut() = None);
    }
}

/// Replaces the record in `run.lock` (this thread's run), if there is one.
#[cfg(unix)]
fn write_record(text: &str) {
    use std::io::{Seek, SeekFrom, Write};
    RECORD.with(|r| {
        if let Some(mut f) = r.borrow().as_ref() {
            let _ = f.set_len(0);
            let _ = f.seek(SeekFrom::Start(0));
            let _ = f.write_all(text.as_bytes());
        }
    });
}

/// `(simee pid, group)` from a `run.lock` record (`pid=<n> pgid=<n>`); `None` when empty or odd.
#[cfg(unix)]
fn recorded_group(text: &str) -> Option<(i32, i32)> {
    let mut pid = None;
    let mut group = None;
    for word in text.split_whitespace() {
        match word.split_once('=') {
            Some(("pid", n)) => pid = n.parse().ok(),
            Some(("pgid", n)) => group = n.parse().ok(),
            _ => {}
        }
    }
    group.filter(|g| *g > 1).map(|g| (pid.unwrap_or(0), g))
}

/// Whether process group `group` has a member (EPERM: one runs as root, which only sudo can
/// signal: still there).
#[cfg(unix)]
fn group_alive(group: i32) -> bool {
    let Some(group) = rustix::process::Pid::from_raw(group) else { return false };
    match rustix::process::test_kill_process_group(group) {
        Ok(()) => true,
        Err(e) => e == rustix::io::Errno::PERM,
    }
}

/// A running step's group, on record (the global, and `run.lock`) until dropped.
#[cfg(unix)]
struct ActiveGroup(i32);

#[cfg(unix)]
impl ActiveGroup {
    fn start(group: i32) -> ActiveGroup {
        ACTIVE_PGID.store(group, std::sync::atomic::Ordering::SeqCst);
        write_record(&format!("pid={} pgid={group}\n", std::process::id()));
        ActiveGroup(group)
    }
}

#[cfg(unix)]
impl Drop for ActiveGroup {
    fn drop(&mut self) {
        let _ = ACTIVE_PGID.compare_exchange(self.0, 0, std::sync::atomic::Ordering::SeqCst, std::sync::atomic::Ordering::SeqCst);
        write_record("");
    }
}

/// How long a hard exit waits after SIGTERM before SIGKILL.
#[cfg(unix)]
const EXIT_GRACE: Duration = Duration::from_secs(2);

/// What a hard exit (a second signal) does for the step running: SIGTERM to its group, SIGKILL
/// after `EXIT_GRACE` if members remain. Allocation-free, and a no-op with no step.
#[cfg(unix)]
pub fn signal_active_group() {
    signal_group(ACTIVE_PGID.load(std::sync::atomic::Ordering::SeqCst), EXIT_GRACE);
}

#[cfg(unix)]
fn signal_group(group: i32, grace: Duration) {
    use rustix::process::{Pid, Signal, kill_process_group};
    let Some(pid) = Pid::from_raw(group).filter(|p| p.as_raw_nonzero().get() > 1) else { return };
    let _ = kill_process_group(pid, Signal::TERM);
    let deadline = std::time::Instant::now() + grace;
    while group_alive(group) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    if group_alive(group) {
        let _ = kill_process_group(pid, Signal::KILL);
    }
}

/// SIGINT, SIGTERM, then SIGKILL to `child`'s process group (its id is the child's pid), each
/// after the group is still there `grace` later. The child is reaped as it goes, so a dead leader
/// doesn't count as the group.
#[cfg(unix)]
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn stop_group(child: &mut std::process::Child, grace: Duration) {
    use rustix::process::{Pid, Signal, kill_process_group, test_kill_process_group};
    let Some(group) = i32::try_from(child.id()).ok().and_then(Pid::from_raw) else {
        let _ = child.kill();
        let _ = child.wait();
        return;
    };
    // EPERM: a member runs as root (sudo's command), which only sudo can signal: still there.
    let alive = || match test_kill_process_group(group) {
        Ok(()) => true,
        Err(e) => e == rustix::io::Errno::PERM,
    };
    for signal in [Signal::INT, Signal::TERM] {
        let _ = kill_process_group(group, signal);
        let deadline = std::time::Instant::now() + grace;
        loop {
            let _ = child.try_wait();
            if !alive() {
                return;
            }
            if std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let _ = kill_process_group(group, Signal::KILL);
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
#[path = "setup_tests.rs"]
mod tests;
