//! `manufacturer_profile` (#2484): a phone maker's keyboard, battery manager and display on a stock Android
//! device, by the methods that set each (`keyboard_profiles`, `fault {kind: kill_profile}`,
//! `display_profile`), which bring their own backends. What each was before the first one applied is kept in
//! the AVD's `simee/manufacturer_profile.json`; `reset`, and applying another, puts it back.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_core::manufacturer::{self, Manufacturer};

use crate::params::str_param;

const RECORD_FILE: &str = "manufacturer_profile.json";

/// What is applied, and what to put back.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
struct Applied {
    oem: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    bundle_id: Option<String>,
    /// The kill profile the app got.
    #[serde(skip_serializing_if = "Option::is_none")]
    kill: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    keyboard_before: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cutout_before: Option<String>,
}

#[derive(Debug)]
enum Request {
    List,
    Describe(Manufacturer),
    Apply { maker: Manufacturer, bundle_id: Option<String> },
    Reset,
}

fn parse(p: &Value) -> Result<Request, String> {
    let maker = || manufacturer::find(str_param(p, "oem").ok_or("missing `oem`: `action: list` names them")?);
    match str_param(p, "action").ok_or("missing `action`: list, describe, apply or reset")? {
        "list" => Ok(Request::List),
        "describe" => Ok(Request::Describe(maker()?)),
        "reset" => Ok(Request::Reset),
        "apply" => {
            let maker = maker()?;
            maker.check_requires(&crate::params::strings(p, "requires"))?;
            let bundle_id = str_param(p, "bundle_id").map(str::to_owned);
            if let Some(kill) = maker.kill.filter(|_| bundle_id.is_none()) {
                return Err(format!("missing `bundle_id`: the app `{}`'s battery manager acts on ({kill})", maker.oem));
            }
            Ok(Request::Apply { maker, bundle_id })
        }
        other => Err(format!("`action` must be list, describe, apply or reset, not `{other}`")),
    }
}

/// The refusals the parameters alone earn.
pub(crate) fn early(p: &Value) -> Result<(), String> {
    parse(p).map(drop)
}

fn read(path: &Path) -> Result<Option<Applied>, String> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| format!("{} isn't simee's manufacturer profile record ({e}); delete it, or fix it, to go on", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn write(path: &Path, applied: &Applied) -> Result<(), String> {
    let at = |e: std::io::Error| format!("{}: {e}", path.display());
    let tmp = path.with_extension(format!("json.{}", std::process::id()));
    let text = serde_json::to_vec(applied).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, path)).map_err(at)
}

/// Another method on the same device.
type Method<'a> = &'a mut dyn FnMut(&str, Value) -> Result<Value, String>;

fn step(facet: &str, done: &Result<Value, String>, what: Value) -> Value {
    match done {
        Ok(_) => json!({"facet": facet, "status": "applied", "value": what}),
        Err(e) => json!({"facet": facet, "status": "failed", "detail": e}),
    }
}

/// `applied`, or `partial` when a step failed.
fn status(steps: &[Value]) -> &'static str {
    if steps.iter().all(|s| s["status"] == "applied") { "applied" } else { "partial" }
}

/// Puts back what `was` changed; the steps that ran. A part that fails stays in the record for the next try.
fn undo(path: &Path, mut was: Applied, on: Method<'_>) -> Result<Vec<Value>, String> {
    let mut steps = Vec::new();
    if let Some(cutout) = was.cutout_before.take() {
        let done = on("display_profile", json!({"cutout": cutout, "nav_mode": "default"}));
        steps.push(step("display", &done, json!(cutout)));
        was.cutout_before = done.is_err().then_some(cutout);
    }
    if let Some((kill, app)) = was.kill.take().zip(was.bundle_id.clone()) {
        let done = on("fault", json!({"kind": "kill_profile", "profile": kill, "bundle_id": app, "on": false}));
        steps.push(step("kill", &done, json!(kill)));
        was.kill = done.is_err().then_some(kill);
    }
    if let Some(keyboard) = was.keyboard_before.take() {
        let done = on("keyboard_profiles", json!({"set": keyboard}));
        steps.push(step("keyboard", &done, json!(keyboard)));
        was.keyboard_before = done.is_err().then_some(keyboard);
    }
    if status(&steps) == "applied" {
        std::fs::remove_file(path).map_err(|e| format!("{}: {e}", path.display()))?;
    } else {
        write(path, &was)?;
    }
    Ok(steps)
}

fn failed(steps: &[Value]) -> String {
    let said = |s: &Value| Some(format!("{}: {}", s["facet"].as_str()?, s["detail"].as_str()?));
    steps.iter().filter_map(said).collect::<Vec<_>>().join("; ")
}

fn apply(path: &Path, maker: &Manufacturer, bundle_id: Option<String>, on: Method<'_>) -> Result<Value, String> {
    let mut now = Applied { oem: maker.oem.to_owned(), bundle_id, ..Applied::default() };
    let previous = read(path)?;
    if let Some(was) = previous.clone() {
        let steps = undo(path, was, on)?;
        if status(&steps) != "applied" {
            return Err(format!("the manufacturer profile applied before wasn't put back, so nothing new was: {}", failed(&steps)));
        }
    }
    let mut steps = Vec::new();
    let done = on("keyboard_profiles", json!({"set": maker.keyboard}));
    now.keyboard_before = done.as_ref().ok().and_then(|r| r["previous"].as_str()).map(str::to_owned);
    steps.push(step("keyboard", &done, json!(maker.keyboard)));
    write(path, &now)?;
    if let Some((kill, app)) = maker.kill.zip(now.bundle_id.clone()) {
        // Recorded first: a recipe that stops part-way has changed something.
        now.kill = Some(kill.to_owned());
        write(path, &now)?;
        let done = on("fault", json!({"kind": "kill_profile", "profile": kill, "bundle_id": app, "on": true}));
        steps.push(step("kill", &done, json!(kill)));
    }
    if maker.display() {
        let before = on("display_profile", json!({}));
        let done = before.and_then(|before| {
            // An overlay simee can't name can't be put back; no cutout is the nearest.
            let cutout = before["cutout"].as_str().filter(|c| *c != "other").unwrap_or("none");
            now.cutout_before = Some(cutout.to_owned());
            write(path, &now)?;
            on("display_profile", json!({"oem": maker.oem}))
        });
        let what = done.as_ref().map_or(Value::Null, |r| json!({"cutout": r["cutout"], "nav_mode": r["nav_mode"]}));
        steps.push(step("display", &done, what));
    }
    if steps.iter().all(|s| s["status"] == "failed") {
        std::fs::remove_file(path).map_err(|e| format!("{}: {e}", path.display()))?;
        return Err(format!("nothing of `{}` applied: {}", maker.oem, failed(&steps)));
    }
    Ok(json!({"action": "apply", "oem": maker.oem, "status": status(&steps), "steps": steps, "replaced": previous.map(|w| w.oem)}))
}

/// `dir` keeps the record; `on` calls another method on the device.
pub(crate) fn run(dir: &Path, p: &Value, on: Method<'_>) -> Result<Value, String> {
    let path = dir.join(RECORD_FILE);
    match parse(p)? {
        Request::List => {
            let all = manufacturer::ALL.iter().map(Manufacturer::describe).collect::<Result<Vec<_>, _>>()?;
            Ok(json!({"action": "list", "profiles": all, "applied": read(&path)?.map(|a| a.oem)}))
        }
        Request::Describe(maker) => Ok(json!({"action": "describe", "profile": maker.describe()?, "applied": read(&path)?.map(|a| a.oem)})),
        Request::Reset => {
            let _one = sim_android::StateLock::take(dir, RECORD_FILE)?;
            let Some(was) = read(&path)? else {
                return Ok(json!({"action": "reset", "status": "applied", "steps": [], "replaced": null}));
            };
            let oem = was.oem.clone();
            let steps = undo(&path, was, on)?;
            Ok(json!({"action": "reset", "status": status(&steps), "steps": steps, "replaced": oem}))
        }
        Request::Apply { maker, bundle_id } => {
            let _one = sim_android::StateLock::take(dir, RECORD_FILE)?;
            apply(&path, &maker, bundle_id, on)
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// The three methods over plain state.
    struct Phone {
        keyboard: String,
        cutout: String,
        killed: Option<String>,
        /// The method that fails.
        broken: &'static str,
    }

    impl Phone {
        fn new() -> Phone {
            Phone { keyboard: "direct".into(), cutout: "none".into(), killed: None, broken: "" }
        }

        fn on(&mut self, method: &str, p: &Value) -> Result<Value, String> {
            if method == self.broken {
                return Err(format!("{method} is broken"));
            }
            match method {
                "keyboard_profiles" => {
                    let previous = std::mem::replace(&mut self.keyboard, p["set"].as_str().unwrap().to_owned());
                    Ok(json!({"previous": previous}))
                }
                "fault" => {
                    assert_eq!(p["bundle_id"], "com.example");
                    self.killed = (p["on"] == true).then(|| p["profile"].as_str().unwrap().to_owned());
                    Ok(json!({}))
                }
                "display_profile" => {
                    if p["oem"].is_string() {
                        self.cutout = "hole".into();
                    } else if let Some(c) = p["cutout"].as_str() {
                        self.cutout = c.to_owned();
                    }
                    Ok(json!({"cutout": self.cutout, "nav_mode": "gesture"}))
                }
                other => panic!("{other}"),
            }
        }

        fn run(&mut self, dir: &Path, p: &Value) -> Result<Value, String> {
            run(dir, p, &mut |method, p| self.on(method, &p))
        }
    }

    #[test]
    fn a_maker_is_applied_replaced_and_put_back() {
        let (mut phone, dir) = (Phone::new(), sim_core::scratch::Scratch::new("simee-maker"));
        phone.cutout = "tall".into();
        let r = phone.run(&dir, &json!({"action": "apply", "oem": "samsung-oneui", "bundle_id": "com.example"})).unwrap();
        assert_eq!((r["status"].as_str(), r["steps"].as_array().unwrap().len()), (Some("applied"), 3), "{r}");
        assert_eq!(
            (phone.keyboard.as_str(), phone.killed.as_deref(), phone.cutout.as_str()),
            ("samsung", Some("samsung-sleeping"), "hole")
        );
        let r = phone.run(&dir, &json!({"action": "apply", "oem": "motorola", "bundle_id": "com.example"})).unwrap();
        assert_eq!(r["replaced"], "samsung-oneui");
        assert_eq!((phone.killed.as_deref(), phone.cutout.as_str()), (Some("motorola-adaptive"), "tall"), "One UI's display is gone");
        assert_eq!(phone.run(&dir, &json!({"action": "list"})).unwrap()["applied"], "motorola");
        phone.run(&dir, &json!({"action": "reset"})).unwrap();
        assert_eq!((phone.keyboard.as_str(), phone.killed.as_deref()), ("direct", None), "as before the first");
        assert_eq!(phone.run(&dir, &json!({"action": "reset"})).unwrap()["steps"], json!([]));
    }

    #[test]
    fn a_part_that_fails_is_said_and_kept_for_the_next_reset() {
        let (mut phone, dir) = (Phone::new(), sim_core::scratch::Scratch::new("simee-maker"));
        phone.broken = "keyboard_profiles";
        let r = phone.run(&dir, &json!({"action": "apply", "oem": "oppo-coloros", "bundle_id": "com.example"})).unwrap();
        assert_eq!((r["status"].as_str(), r["steps"][0]["detail"].as_str()), (Some("partial"), Some("keyboard_profiles is broken")));
        phone.broken = "fault";
        assert_eq!(phone.run(&dir, &json!({"action": "reset"})).unwrap()["status"], "partial");
        let e = phone.run(&dir, &json!({"action": "apply", "oem": "pixel-baseline"})).unwrap_err();
        assert!(e.contains("wasn't put back, so nothing new was: kill: fault is broken"), "{e}");
        phone.broken = "keyboard_profiles";
        let e = phone.run(&dir, &json!({"action": "apply", "oem": "pixel-baseline"})).unwrap_err();
        assert!(e.contains("nothing of `pixel-baseline` applied"), "{e}");
        assert_eq!(phone.run(&dir, &json!({"action": "list"})).unwrap()["applied"], Value::Null);
        assert_eq!(phone.killed, None);
    }

    #[test]
    fn a_call_that_can_t_work_changes_nothing() {
        for (p, says) in [
            (json!({"action": "apply", "oem": "samsung-oneui"}), "missing `bundle_id`"),
            (json!({"action": "apply", "oem": "samsung-oneui", "bundle_id": "com.example", "requires": ["knox"]}), "hardware"),
            (json!({"action": "apply"}), "missing `oem`"),
            (json!({}), "missing `action`"),
        ] {
            let e = early(&p).unwrap_err();
            assert!(e.contains(says), "{e}");
        }
    }
}
