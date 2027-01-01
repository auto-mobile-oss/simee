//! `window_mode` (#2483): moving an Android task between windowing modes with stock commands.
//! The commands differ by release and image, so a mode has an ordered list of candidates, and the
//! caller reads `dumpsys activity activities` back after each ([`crate::tasks`]) and stops at the
//! first that reached the mode. A command a release lacks costs one attempt, never a wrong
//! answer. Reasoning per API level: docs/android.md "Window modes".
//!
//! - fullscreen, freeform: `am start --windowingMode <n>` of the task's own root component with
//!   the launcher's flags, so the running task is brought forward, not stacked. Freeform first
//!   sets `enable_freeform_support` and `force_resizable_activities` (a phone image has them off).
//! - bounds: `am task resize <id> <l> <t> <r> <b>`, which only a freeform or multi-window task
//!   takes.
//! - pinned (picture in picture): no command puts an arbitrary app there. The app has to declare
//!   `supportsPictureInPicture` and enter it when the user leaves it, so this brings the task
//!   forward and presses Home.
//! - split: the WM Shell's `moveToSideStage <task> <position>`, through `dumpsys activity service
//!   SystemUIService WMShell`, registered with the module name from Android 14 and bare in 12L and
//!   13 (API 32+; earlier levels have no shell command).

use serde_json::Value;

use crate::tasks::{Bounds, Task};

/// `FLAG_ACTIVITY_NEW_TASK | FLAG_ACTIVITY_RESET_TASK_IF_NEEDED`: a launcher icon's flags.
const LAUNCHER_FLAGS: &str = "0x10200000";
/// The first API level whose split screen is the WM Shell's (12L).
pub const SHELL_SPLIT_MIN_API: u32 = 32;
/// The settings freeform windows need on a phone image.
pub const FREEFORM_SETTINGS: [&str; 2] = ["enable_freeform_support", "force_resizable_activities"];

const WM_SHELL: &str = "dumpsys activity service SystemUIService WMShell";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Fullscreen,
    Freeform,
    /// Picture in picture.
    Pinned,
    Split,
}

impl Mode {
    pub const CHOICES: &'static str = "fullscreen|freeform|pip|split";

    pub fn parse(s: &str) -> Result<Mode, String> {
        match s {
            "fullscreen" => Ok(Mode::Fullscreen),
            "freeform" => Ok(Mode::Freeform),
            "pip" | "pinned" => Ok(Mode::Pinned),
            "split" => Ok(Mode::Split),
            other => Err(format!("mode must be one of {}, not `{other}`", Self::CHOICES)),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Fullscreen => "fullscreen",
            Mode::Freeform => "freeform",
            Mode::Pinned => "pip",
            Mode::Split => "split",
        }
    }

    /// Whether a task in the windowing mode `dumpsys` prints is in this mode.
    pub fn is(self, dumpsys_mode: Option<&str>) -> bool {
        match (self, dumpsys_mode) {
            (Mode::Fullscreen, Some("fullscreen")) | (Mode::Freeform, Some("freeform")) | (Mode::Pinned, Some("pinned")) => true,
            (Mode::Split, Some(m)) => matches!(m, "multi-window" | "split-screen-primary" | "split-screen-secondary"),
            _ => false,
        }
    }

    /// `WindowConfiguration.WINDOWING_MODE_*` for `am start --windowingMode`.
    fn windowing_mode(self) -> u32 {
        match self {
            Mode::Freeform => 5,
            _ => 1,
        }
    }
}

/// Which stage of the split screen the task takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    TopLeft,
    BottomRight,
}

impl Side {
    pub const CHOICES: &'static str = "top|left|bottom|right";

    pub fn parse(s: &str) -> Result<Side, String> {
        match s {
            "top" | "left" => Ok(Side::TopLeft),
            "bottom" | "right" => Ok(Side::BottomRight),
            other => Err(format!("side must be one of {}, not `{other}`", Self::CHOICES)),
        }
    }

    fn position(self) -> u32 {
        match self {
            Side::TopLeft => 0,
            Side::BottomRight => 1,
        }
    }
}

/// The task to move.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Task(u32),
    Package(String),
}

/// A `window_mode` call with its parameters checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub target: Target,
    pub mode: Mode,
    pub bounds: Option<Bounds>,
    pub side: Side,
}

impl Request {
    pub fn parse(
        task: Option<&Value>,
        package: Option<&str>,
        mode: &str,
        bounds: Option<&Value>,
        side: Option<&str>,
    ) -> Result<Request, String> {
        let target = match (task.filter(|v| !v.is_null()), package) {
            (Some(_), Some(_)) => return Err("give `task` or `bundle_id`, not both".into()),
            (Some(t), None) => Target::Task(task_id(t)?),
            (None, Some(p)) => Target::Package(crate::wear::package_name(p)?.to_owned()),
            (None, None) => return Err("missing parameter `task` (a task id from `tasks`) or `bundle_id`".into()),
        };
        let mode = Mode::parse(mode)?;
        let bounds = bounds.filter(|v| !v.is_null()).map(parse_bounds).transpose()?;
        if bounds.is_some() && mode != Mode::Freeform {
            return Err(format!("bounds apply to freeform windows only, not `{}`", mode.as_str()));
        }
        let side = match side {
            Some(s) if mode != Mode::Split => return Err(format!("side `{s}` applies to split only")),
            Some(s) => Side::parse(s)?,
            None => Side::BottomRight,
        };
        Ok(Request { target, mode, bounds, side })
    }
}

fn task_id(v: &Value) -> Result<u32, String> {
    let id = match v {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    };
    id.and_then(|n| u32::try_from(n).ok())
        .filter(|n| *n > 0)
        .ok_or_else(|| format!("task must be a task id (a positive whole number), not {v}"))
}

/// Bounds as `{left, top, right, bottom}` or `[left, top, right, bottom]`, whole pixels, with a
/// positive size.
fn parse_bounds(v: &Value) -> Result<Bounds, String> {
    let int = |v: &Value| v.as_i64().and_then(|n| i32::try_from(n).ok());
    let parts = match v {
        Value::Object(o) => ["left", "top", "right", "bottom"].map(|k| o.get(k).and_then(int)),
        Value::Array(a) if a.len() == 4 => [int(&a[0]), int(&a[1]), int(&a[2]), int(&a[3])],
        _ => [None; 4],
    };
    let [Some(left), Some(top), Some(right), Some(bottom)] = parts else {
        return Err(format!("bounds must be {{left, top, right, bottom}} in whole pixels, not {v}"));
    };
    if right <= left || bottom <= top {
        return Err(format!("bounds {left},{top} to {right},{bottom} are empty: right must exceed left and bottom exceed top"));
    }
    Ok(Bounds { left, top, right, bottom })
}

/// What to run for a request against the task as it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    /// Commands that put the task where the candidates can act on it; each must not fail.
    pub prepare: Vec<String>,
    /// Alternatives, tried in order until the task reads back in the mode.
    pub candidates: Vec<String>,
    /// After the mode is reached, `am task resize`.
    pub resize: Option<String>,
}

fn launch(component: &str, windowing_mode: u32) -> String {
    format!(
        "am start -a android.intent.action.MAIN -c android.intent.category.LAUNCHER -f {LAUNCHER_FLAGS} -n {} --windowingMode {windowing_mode}",
        crate::intent::quote(component)
    )
}

/// A WM Shell command in both registrations: with its module name (Android 14+), then bare.
fn wm_shell(module: &str, command: &str) -> Vec<String> {
    vec![format!("{WM_SHELL} {module} {command}"), format!("{WM_SHELL} {command}")]
}

/// The plan for moving `task` as `req` asks; an error says why the release or the task can't.
pub fn plan(req: &Request, task: &Task, api: Option<u32>) -> Result<Plan, String> {
    let component = task.start_component().ok_or_else(|| format!("task {} has no activity to bring forward", task.id))?;
    let in_split = Mode::Split.is(task.mode.as_deref());
    let mut plan = Plan { prepare: Vec::new(), candidates: Vec::new(), resize: None };
    match req.mode {
        Mode::Fullscreen => {
            if in_split && api.is_none_or(|a| a >= SHELL_SPLIT_MIN_API) {
                plan.candidates.extend(wm_shell("splitscreen", &format!("exitSplitScreen {}", task.id)));
            }
            plan.candidates.push(launch(component, 1));
        }
        Mode::Freeform => {
            plan.candidates.push(launch(component, Mode::Freeform.windowing_mode()));
            plan.resize = req.bounds.map(|b| format!("am task resize {} {} {} {} {}", task.id, b.left, b.top, b.right, b.bottom));
        }
        Mode::Pinned => {
            if !task.resumed || task.mode.as_deref() != Some("fullscreen") {
                plan.prepare.push(launch(component, 1));
            }
            plan.candidates.push("input keyevent KEYCODE_HOME".to_owned());
        }
        Mode::Split => {
            if api.is_some_and(|a| a < SHELL_SPLIT_MIN_API) {
                return Err(format!(
                    "split needs the WM Shell's split screen (API {SHELL_SPLIT_MIN_API}+); this is API {}",
                    api.unwrap_or(0)
                ));
            }
            // The shell doesn't split a freeform window.
            if task.mode.as_deref() == Some("freeform") {
                plan.prepare.push(launch(component, 1));
            }
            plan.candidates.extend(wm_shell("splitscreen", &format!("moveToSideStage {} {}", task.id, req.side.position())));
        }
    }
    Ok(plan)
}

/// Why a command's output is a refusal: `am` and `cmd` often exit 0 on failure, printing an
/// `Error:` line or a Java exception instead.
pub fn refusal(out: &str) -> Option<String> {
    if let Some(cause) = sim_core::shell_error::cause(out) {
        return Some(cause);
    }
    out.lines()
        .map(str::trim)
        .find(|l| {
            l.starts_with("Error:")
                || l.starts_with("Error type")
                || l.starts_with("Exception")
                || l.starts_with("java.lang.")
                || l.starts_with("Unknown command")
                || l.starts_with("Bad component name")
                || l.starts_with("Security exception")
        })
        .map(str::to_owned)
}

/// Whether `task` reads back as `req` asks: in the mode, and at the bounds when given.
pub fn reached(req: &Request, task: &Task) -> bool {
    req.mode.is(task.mode.as_deref()) && req.bounds.is_none_or(|b| task.bounds == Some(b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn task(mode: &str, resumed: bool) -> Task {
        Task {
            id: 12,
            root_activity: Some("com.example.app/.MainActivity".into()),
            mode: Some(mode.into()),
            resumed,
            activities: vec![crate::tasks::Activity { component: "com.example.app/.MainActivity".into(), index: 0 }],
            ..Task::default()
        }
    }

    fn req(mode: &str, bounds: Option<Value>) -> Request {
        Request::parse(Some(&json!(12)), None, mode, bounds.as_ref(), None).expect("request")
    }

    #[test]
    fn parameters_are_checked_before_anything_is_built() {
        assert_eq!(Request::parse(None, Some("com.example.app"), "pip", None, None).expect("pip").mode, Mode::Pinned);
        assert_eq!(Request::parse(Some(&json!("12")), None, "split", None, Some("top")).expect("split").side, Side::TopLeft);
        for (task, package, mode, bounds, side, want) in [
            (None, None, "freeform", None, None, "missing parameter"),
            (Some(json!(12)), Some("com.example.app"), "freeform", None, None, "not both"),
            (Some(json!(0)), None, "freeform", None, None, "task id"),
            (Some(json!("1; reboot")), None, "freeform", None, None, "task id"),
            (None, Some("x; reboot"), "freeform", None, None, "isn't a package name"),
            (Some(json!(12)), None, "tiled", None, None, "mode must be"),
            (Some(json!(12)), None, "freeform", Some(json!({"left": 0, "top": 0, "right": 0, "bottom": 10})), None, "empty"),
            (Some(json!(12)), None, "freeform", Some(json!([0, 0, "9; id", 10])), None, "whole pixels"),
            (Some(json!(12)), None, "fullscreen", Some(json!([0, 0, 9, 10])), None, "freeform windows only"),
            (Some(json!(12)), None, "freeform", None, Some("top"), "split only"),
            (Some(json!(12)), None, "split", None, Some("middle"), "side must be"),
        ] {
            let e = Request::parse(task.as_ref(), package, mode, bounds.as_ref(), side).expect_err(want);
            assert!(e.contains(want), "{e}");
        }
    }

    #[test]
    fn freeform_starts_the_task_in_mode_5_and_resizes() {
        let r = req("freeform", Some(json!([100, 200, 700, 900])));
        let p = plan(&r, &task("fullscreen", true), Some(34)).expect("plan");
        assert_eq!(
            p.candidates,
            [
                "am start -a android.intent.action.MAIN -c android.intent.category.LAUNCHER -f 0x10200000 -n 'com.example.app/.MainActivity' --windowingMode 5"
            ]
        );
        assert_eq!(p.resize.as_deref(), Some("am task resize 12 100 200 700 900"));
        assert!(p.prepare.is_empty());
    }

    #[test]
    fn split_tries_the_module_prefixed_command_first_and_needs_api_32() {
        let r = req("split", None);
        let p = plan(&r, &task("fullscreen", true), Some(34)).expect("plan");
        assert_eq!(
            p.candidates,
            [
                "dumpsys activity service SystemUIService WMShell splitscreen moveToSideStage 12 1",
                "dumpsys activity service SystemUIService WMShell moveToSideStage 12 1"
            ]
        );
        assert!(plan(&r, &task("fullscreen", true), Some(30)).expect_err("api 30").contains("API 32+"));
        // A freeform window is returned to fullscreen before the shell splits it.
        assert_eq!(plan(&r, &task("freeform", true), Some(34)).expect("freeform").prepare.len(), 1);
    }

    #[test]
    fn leaving_split_tries_the_shell_then_a_fullscreen_start() {
        let p = plan(&req("fullscreen", None), &task("multi-window", true), Some(34)).expect("plan");
        assert_eq!(p.candidates.len(), 3);
        assert!(p.candidates[0].ends_with("splitscreen exitSplitScreen 12"));
        assert!(p.candidates[2].ends_with("--windowingMode 1"));
        assert_eq!(plan(&req("fullscreen", None), &task("fullscreen", true), Some(34)).expect("plan").candidates.len(), 1);
    }

    #[test]
    fn pip_brings_the_task_forward_then_presses_home() {
        let p = plan(&req("pip", None), &task("fullscreen", false), Some(34)).expect("plan");
        assert_eq!((p.prepare.len(), p.candidates.as_slice()), (1, ["input keyevent KEYCODE_HOME".to_owned()].as_slice()));
        assert!(plan(&req("pip", None), &task("fullscreen", true), Some(34)).expect("plan").prepare.is_empty());
    }

    #[test]
    fn a_component_is_quoted_for_the_guests_shell() {
        let mut t = task("fullscreen", true);
        t.root_activity = Some("a.b/.C'; reboot; '".into());
        t.activities.clear();
        let p = plan(&req("freeform", None), &t, None).expect("plan");
        assert!(p.candidates[0].contains(r"-n 'a.b/.C'\''; reboot; '\''' "), "{}", p.candidates[0]);
    }

    #[test]
    fn reached_checks_the_mode_and_the_bounds() {
        let r = req("freeform", Some(json!([100, 200, 700, 900])));
        let mut t = task("freeform", true);
        assert!(!reached(&r, &t), "no bounds yet");
        t.bounds = Some(Bounds { left: 100, top: 200, right: 700, bottom: 900 });
        assert!(reached(&r, &t));
        t.bounds = Some(Bounds { left: 0, top: 0, right: 700, bottom: 900 });
        assert!(!reached(&r, &t), "clamped bounds are a mismatch");
        assert!(reached(&req("split", None), &task("split-screen-secondary", true)));
        assert!(!reached(&req("pip", None), &task("fullscreen", true)));
    }

    #[test]
    fn refusals_are_read_from_the_output() {
        assert_eq!(
            refusal("Starting: Intent { }\nError type 3\nError: Activity class does not exist.\n"),
            Some("Error: Activity class does not exist.".into())
        );
        assert_eq!(refusal("Exception occurred while executing 'resize':\n"), Some("Exception occurred while executing 'resize':".into()));
        assert_eq!(refusal("Starting: Intent { act=android.intent.action.MAIN }\n"), None);
        assert_eq!(refusal(""), None);
    }
}
