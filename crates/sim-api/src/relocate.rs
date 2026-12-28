//! `relocate` (#5613): a stopped AVD moved to another AVD home, another volume included. The work,
//! and how an interrupted move is finished, is `emu_avd::relocate`'s.
//!
//! The method finds the device itself, not through the dispatcher: a move that was killed near its
//! end has already taken the device out of the old home, and the call that finishes it names a
//! device no listing has.

use std::path::Path;

use serde_json::{Value, json};
use sim_android::Android;
use sim_core::platform::Platform;

use crate::methods::Session;
use crate::params::{need_str, str_param};

/// Whether the call moves the device, and doesn't only plan it.
pub(crate) fn executes(p: &Value) -> bool {
    p.get("dry_run").and_then(Value::as_bool) == Some(false)
}

pub(crate) fn call(s: &mut Session, p: &Value) -> Result<Value, String> {
    let named = need_str(p, "device")?.to_owned();
    let udid = match crate::methods::resolve(s, p) {
        Ok((Platform::Android, udid)) => udid,
        // A name no AVD has resolves to iOS, listed there or not.
        Ok((Platform::Ios, udid)) if is_simulator(s, &named, &udid) => {
            return Err(sim_core::error_detail::coded(
                "unsupported",
                "`relocate` moves Android virtual devices; simulators can't be moved yet (#5613)",
            ));
        }
        // The rest of an interrupted move knows the device; anything else fails as unknown there.
        _ => named,
    };
    let android = s.android.backend().clone();
    relocate(&android, &udid, p)
}

fn is_simulator(s: &mut Session, named: &str, udid: &str) -> bool {
    let listed = crate::methods::simulators(s).unwrap_or_default();
    listed.iter().any(|d| d.udid.eq_ignore_ascii_case(udid) || d.name == named)
}

fn relocate(android: &Android, avd: &str, p: &Value) -> Result<Value, String> {
    let home = Path::new(need_str(p, "to")?);
    if !home.is_absolute() {
        return Err(sim_core::error_detail::coded("bad_request", format!("`to` is an absolute path, not `{}`", home.display())));
    }
    let plan = android.plan_relocate(avd, home).map_err(|e| match e.strip_prefix("unknown AVD") {
        Some(_) => format!("no device matches `{avd}`: {e}"),
        None => e,
    })?;
    let blocker = plan.blocker();
    let mut r = json!({
        "device": plan.name,
        "from": plan.from,
        "to": plan.to,
        "files": plan.files,
        "bytes": plan.bytes,
        "needs_bytes": plan.needs,
        "clones": plan.abilities.clones,
        "keeps_holes": plan.abilities.holes,
        "resumes": plan.resumes,
        "plan_token": plan.token,
        "dry_run": !executes(p),
        "executed": false,
    });
    if let Some(free) = plan.free {
        r["free_bytes"] = json!(free);
    }
    if !executes(p) {
        if let Some(why) = blocker {
            r["blocked"] = json!(why);
        }
        r["next"] = json!(format!("repeat with `dry_run: false` and `plan_token: \"{}\"` to move it", plan.token));
        return Ok(r);
    }
    match str_param(p, "plan_token") {
        Some(t) if t == plan.token => {}
        Some(_) => return Err("that `plan_token` is another move's: plan this one first, with no `dry_run`".into()),
        None => return Err("`relocate` runs a plan that was reviewed: call it without `dry_run` first, then with its `plan_token`".into()),
    }
    let moved = android.relocate(avd, home)?;
    r["executed"] = json!(true);
    if let Some(kind) = moved.copied {
        r["copied"] = json!(kind.label());
    }
    r["note"] = json!(format!("simee finds it with --avd-dir {0} (or SIMEE_AVD_DIR={0})", home.display()));
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plan_runs_with_its_token_and_a_finished_move_is_the_only_copy() {
        let root = std::env::temp_dir().join(format!("simee-relocate-api-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("root");
        let root = root.canonicalize().expect("root");
        let (old, new) = (root.join("a/avd"), root.join("b/avd"));
        std::fs::create_dir_all(old.join("dev.avd/simee")).expect("avd");
        std::fs::write(old.join("dev.avd/config.ini"), "AvdId=dev\n").expect("config");
        std::fs::write(old.join("dev.avd/simee/userdata.img"), "data").expect("disk");
        std::fs::write(old.join("dev.ini"), format!("path={}\n", old.join("dev.avd").display())).expect("pointer");
        let mut android = Android::new(emu_avd::Env { sdk_root: None, avd_home: old.clone() });
        android.running_dir = None;

        let mut p = json!({"device": "dev", "to": new});
        let plan = relocate(&android, "dev", &p).expect("plan");
        assert_eq!((&plan["dry_run"], &plan["executed"], &plan["files"]), (&json!(true), &json!(false), &json!(2)), "{plan}");
        assert!(old.join("dev.avd").is_dir() && !new.exists());
        p["dry_run"] = json!(false);
        assert!(relocate(&android, "dev", &p).expect_err("no token").contains("plan_token"));
        p["plan_token"] = json!("0000000000000000");
        assert!(relocate(&android, "dev", &p).expect_err("another's").contains("another move's"));
        p["plan_token"] = plan["plan_token"].clone();
        let r = relocate(&android, "dev", &p).expect("move");
        assert_eq!((&r["executed"], &r["to"]), (&json!(true), &json!(new.join("dev.avd"))), "{r}");
        assert!(r["note"].as_str().is_some_and(|n| n.contains("--avd-dir")), "{r}");
        assert!(!old.join("dev.avd").exists() && new.join("dev.avd/simee/userdata.img").is_file());
        assert!(relocate(&android, "dev", &p).expect_err("gone").starts_with("no device matches `dev`"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn only_dry_run_false_moves() {
        assert!(!executes(&json!({})) && !executes(&json!({"dry_run": true})) && executes(&json!({"dry_run": false})));
    }
}
