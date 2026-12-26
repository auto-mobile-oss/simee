//! `integrity` (#2514): what an Android device shows an app's root and emulator checks, and turning
//! signs of root on and off for apps. The signals and scripts are `sim_core::integrity`'s; SELinux's
//! mode is `fault`'s `selinux_permissive`, in the same record, so a fault reset puts it back too.

use std::path::Path;

use serde_json::{Value, json};
use sim_core::integrity::{Overrides, Reading, Request, SIGNALS, apply_script, parse_reading, read_script};

use crate::android_fault::{Plan, Shell, apply, read_record};

/// Runs `script`, as root when it is there.
fn sh(sh: &impl Shell, prefix: &[String], script: String) -> Result<(String, Option<i32>), String> {
    let mut argv = prefix.to_vec();
    argv.extend(["sh".to_owned(), "-c".to_owned(), script]);
    sh.run(&argv)
}

fn read(shell: &impl Shell, root: Option<&[String]>) -> Result<Reading, String> {
    parse_reading(&sh(shell, root.unwrap_or_default(), read_script(root.is_some()))?.0)
}

pub(crate) fn call(shell: &impl Shell, record: Option<&Path>, req: &Request) -> Result<Value, String> {
    let root = shell.root_prefix();
    let before = read(shell, root.as_deref().ok())?;
    let answer = |r: &Reading| json!({"signals": r.to_json(), "seen_by": if root.is_ok() { "apps" } else { "adb" }});
    let want = match req {
        Request::Read => return Ok(answer(&before)),
        Request::Reset => Default::default(),
        Request::Set(want) => want.clone(),
    };
    let over = if *req == Request::Reset { Overrides::new() } else { before.plan(&want) };
    if over != before.overrides {
        let prefix =
            root.as_ref().map_err(|why| format!("changing what apps see needs root: {why}; use a google_apis or userdebug image"))?;
        let (out, code) = sh(shell, prefix, apply_script(&over))?;
        if code != Some(0) {
            return Err(format!("the signals weren't changed: {}", out.trim()));
        }
    }
    let selinux = match req {
        // Only what simee made permissive.
        Request::Reset => read_record(record)?.selinux_permissive.then_some(false),
        _ => want.get("selinux-permissive").copied().filter(|on| *on != before.active("selinux-permissive")),
    };
    if let Some(on) = selinux {
        apply(shell, record, &Plan::Selinux(on))?;
    }
    let after = read(shell, root.as_deref().ok())?;
    let changed: Vec<&str> = SIGNALS.iter().map(|s| s.id).filter(|id| before.active(id) != after.active(id)).collect();
    // Asked for, and not so: the image's own, or a file outside the system directories.
    let unchanged: Vec<&str> = want.iter().filter(|(id, on)| after.active(id) != **on).map(|(id, _)| *id).collect();
    let mut out = answer(&after);
    if over != before.overrides {
        out["note"] = json!("an app that was running keeps what it saw: terminate it, then launch it");
    }
    out["changed"] = json!(changed);
    out["unchanged"] = json!(unchanged);
    Ok(out)
}

#[cfg(test)]
#[path = "integrity_tests.rs"]
mod tests;
