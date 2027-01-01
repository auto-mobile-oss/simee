//! `tasks` and `window_mode` on Android (#2483): the task list with its activity stacks and
//! windowing modes, and moving a task between fullscreen, freeform, split screen and picture in
//! picture. Two backends (#2428): stock is adb (`dumpsys activity activities`, `am`, the WM
//! Shell). Native reads `tasks` through simee's guest agent (`sim_android::settings_agent`, the
//! app_process server, from API 30), which asks the activity service for the same dump with no
//! shell; `window_mode`'s native path isn't built, so `backend::DECLARED` says missing and `auto`
//! runs stock. The parsing and the commands are `sim_guest::tasks`'s and `sim_guest::window_mode`'s;
//! this runs them, reading the dump back after each command until the task shows the mode.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_guest::tasks::Tasks;
use sim_guest::window_mode::{self, FREEFORM_SETTINGS, Mode, Request, Target};

use crate::android_ime::{Agent, DeviceAgent};
use crate::params::{app_param, str_param};

/// Why a task that isn't in picture in picture after Home stays out of it, and where that left it.
const PIP_IS_THE_APPS: &str = " (no command puts an app in picture in picture: its activity must declare `supportsPictureInPicture` and \
     enter it as the user leaves; Home was pressed for that, so the app is in the background now)";

/// Why `window_mode` has no native path yet: what `backend: native` answers.
pub const NATIVE_MISSING: &str =
    "this has no native path yet (ActivityTaskManager's calls from an app_process server); use backend stock or auto";

/// `tasks`' native check: the device has adb and this host can supply the agent. Touches no device.
pub fn native_agent<'a>(d: &sim_android::Device, android: &'a sim_android::Android) -> Result<DeviceAgent<'a>, String> {
    let adb = d.adb(android)?;
    sim_android::settings_agent::available(android)?;
    Ok(DeviceAgent { adb, android })
}

/// `tasks`' native path: the agent's dump of the activity service, parsed as stock's is.
pub fn tasks_native(agent: &impl Agent) -> Result<Value, String> {
    let reply = agent.request(&sim_guest::tasks::agent_request()).map_err(|e| format!("tasks: {e}"))?;
    Ok(sim_guest::tasks::from_agent(&reply)?.to_json())
}

/// How long each command gets to show in the dump, and how often the dump is read.
const SETTLE: Duration = Duration::from_secs(3);
const EVERY: Duration = Duration::from_millis(250);

#[cfg(any(test, feature = "testing"))]
thread_local! {
    /// A test's shorter [`SETTLE`], so a command that never takes isn't waited out for 3 s.
    static TEST_SETTLE: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
}

/// [`SETTLE`], or a test's shorter one.
fn settle() -> Duration {
    #[cfg(any(test, feature = "testing"))]
    if let Some(d) = TEST_SETTLE.get() {
        return d;
    }
    SETTLE
}

/// Shortens [`SETTLE`] for the calling test thread.
#[cfg(all(any(test, feature = "testing"), unix))]
pub fn settle_for_test(d: Duration) {
    TEST_SETTLE.set(Some(d));
}

/// The device's adb for a stock path: always the binary (the stock tool), never simee's own client,
/// whatever the device has.
pub fn stock_adb(d: &sim_android::Device, android: &sim_android::Android) -> Result<sim_android::apps::Adb, String> {
    d.adb_stock(android)
}

/// `tasks`' stock path: the dump, parsed.
pub fn tasks_stock(adb: &sim_android::apps::Adb) -> Result<Value, String> {
    Ok(read(adb)?.to_json())
}

fn read(adb: &sim_android::apps::Adb) -> Result<Tasks, String> {
    Ok(sim_guest::tasks::parse(&adb.activities_dump()?))
}

/// `window_mode`'s parameters, checked before anything reaches the device.
pub fn request(p: &Value) -> Result<Request, String> {
    let mode = str_param(p, "mode").ok_or("missing string parameter `mode` (fullscreen|freeform|pip|split)")?;
    Request::parse(p.get("task"), app_param(p), mode, p.get("bounds"), str_param(p, "side"))
}

/// `window_mode`'s stock path. `api` is the guest's API level when known.
pub fn window_mode_stock(adb: &sim_android::apps::Adb, req: &Request, api: Option<u32>) -> Result<Value, String> {
    let tasks = read(adb)?;
    let task = match &req.target {
        Target::Task(id) => tasks.get(*id).ok_or_else(|| format!("no task {id} (`tasks` lists them)"))?,
        Target::Package(package) => {
            tasks.for_package(package).ok_or_else(|| format!("`{package}` has no task (launch it first; `tasks` lists them)"))?
        }
    };
    let (id, previous) = (task.id, task.mode.clone());
    let mut out = json!({"task": id, "package": task.package(), "mode": req.mode.as_str(), "previous_mode": previous});
    if window_mode::reached(req, task) {
        out["windowing_mode"] = json!(task.mode);
        out["bounds"] = json!(task.bounds.map(sim_guest::tasks::Bounds::to_json));
        out["changed"] = json!(false);
        out["attempts"] = json!([]);
        return Ok(out);
    }
    let plan = window_mode::plan(req, task, api)?;
    let mut changed_settings = serde_json::Map::new();
    let mut restore = Vec::new();
    if req.mode == Mode::Freeform {
        for key in FREEFORM_SETTINGS {
            let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
            let was = sim_guest::settings_provider::parse_get(&adb.settings(&args(&["get", "global", key]))?);
            if was.as_deref() != Some("1") {
                adb.settings(&args(&["put", "global", key, "1"]))?;
                changed_settings.insert(key.to_owned(), json!(was));
                // The `settings` call that puts it back.
                restore.push(match &was {
                    Some(v) => json!({"action": "put", "namespace": "global", "key": key, "value": v}),
                    None => json!({"action": "delete", "namespace": "global", "key": key}),
                });
            }
        }
    }
    for command in &plan.prepare {
        adb.window_command(command)?;
    }
    // The mode comes first; bounds are asked of a task that is already in it.
    let mode_only = Request { bounds: None, ..req.clone() };
    let mut attempts = Vec::new();
    let mut reached_by = None;
    for command in &plan.candidates {
        match adb.window_command(command) {
            Err(e) => attempts.push(json!({"command": command, "outcome": "failed", "detail": e})),
            Ok(_) if settled(adb, id, &mode_only)?.is_some() => {
                attempts.push(json!({"command": command, "outcome": "ok"}));
                reached_by = Some(command.clone());
                break;
            }
            Ok(_) => attempts.push(json!({"command": command, "outcome": "not_reached"})),
        }
    }
    let Some(method) = reached_by else {
        let was = if changed_settings.is_empty() {
            String::new()
        } else {
            format!(" (it left {} set to 1: they were {})", FREEFORM_SETTINGS.join(" and "), Value::Object(changed_settings))
        };
        let home_ran = attempts.iter().any(|a| a["outcome"] == "not_reached");
        let why = if req.mode == Mode::Pinned && home_ran { PIP_IS_THE_APPS } else { "" };
        return Err(format!(
            "task {id} didn't reach {}{why}: {}{was}",
            req.mode.as_str(),
            serde_json::to_string(&attempts).unwrap_or_default()
        ));
    };
    if let Some(resize) = &plan.resize {
        adb.window_command(resize)?;
        attempts.push(json!({"command": resize, "outcome": "ok"}));
    }
    let Some(task) = settled(adb, id, req)? else {
        let now = read(adb)?;
        let at = now.get(id).and_then(|t| t.bounds).map(|b| format!("{},{} to {},{}", b.left, b.top, b.right, b.bottom));
        let left = if changed_settings.is_empty() {
            String::new()
        } else {
            format!(" (it left {} set to 1: they were {})", FREEFORM_SETTINGS.join(" and "), Value::Object(changed_settings))
        };
        return Err(format!(
            "task {id} is {} but its bounds read {} (the system may clamp them to the display or the app's minimum size){left}",
            req.mode.as_str(),
            at.unwrap_or_else(|| "empty".to_owned())
        ));
    };
    out["windowing_mode"] = json!(task.mode);
    out["bounds"] = json!(task.bounds.map(sim_guest::tasks::Bounds::to_json));
    out["changed"] = json!(true);
    out["method"] = json!(method);
    out["attempts"] = json!(attempts);
    if !changed_settings.is_empty() {
        out["settings_before"] = Value::Object(changed_settings);
        // Not applied by this call: each is a `settings` call's parameters (docs/android.md "Window modes").
        out["restore"] = json!(restore);
    }
    Ok(out)
}

/// The task `id` once it reads as `req` asks, within [`SETTLE`]; `None` if it never does.
fn settled(adb: &sim_android::apps::Adb, id: u32, req: &Request) -> Result<Option<sim_guest::tasks::Task>, String> {
    let start = Instant::now();
    loop {
        if let Some(task) = read(adb)?.tasks.into_iter().find(|t| t.id == id)
            && window_mode::reached(req, &task)
        {
            return Ok(Some(task));
        }
        if start.elapsed() >= settle() {
            return Ok(None);
        }
        std::thread::sleep(EVERY);
    }
}
