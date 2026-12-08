//! `tooling_xcode` (#866): simee's own Xcode selection. A pin is one developer directory saved in
//! `<state dir>/xcode-pin`; `sim_apple_tooling::xcode_host::resolve` prefers it to the `xcode-select` link
//! and exports it as `DEVELOPER_DIR` to every child, so simee and what it runs use that Xcode
//! while `xcode-select` (and anything else on the host) is untouched. No sudo. The choice itself
//! is `sim_apple_tooling::xcode`'s.

use std::path::Path;

use serde_json::{Value, json};
use sim_apple_tooling::xcode_host;

use crate::params::{opt_bool, str_param};

/// `developer_dir` and `unpin`; naming both is refused.
pub(crate) fn options(p: &Value) -> Result<(Option<&str>, bool), String> {
    let unpin = opt_bool(p, "unpin")?.unwrap_or(false);
    let dir = str_param(p, "developer_dir");
    if unpin && dir.is_some() {
        return Err("`developer_dir` pins and `unpin` releases the pin: give one".into());
    }
    Ok((dir, unpin))
}

/// Reads the pin and the Xcode in use, or sets or clears the pin first.
pub fn xcode(state_dir: &Path, developer_dir: Option<&str>, unpin: bool) -> Result<Value, String> {
    let mut changed = None;
    if let Some(arg) = developer_dir {
        let target = xcode_host::pin_target(arg)?;
        let was = xcode_host::read_pin(state_dir);
        xcode_host::write_pin(state_dir, &target.dir).map_err(|e| format!("{}: {e}", xcode_host::pin_path(state_dir).display()))?;
        changed = Some(was.as_deref() != Some(target.dir.as_str()));
    } else if unpin {
        changed = Some(xcode_host::clear_pin(state_dir).map_err(|e| format!("{}: {e}", xcode_host::pin_path(state_dir).display()))?);
    }
    Ok(report(state_dir, changed))
}

fn report(state_dir: &Path, changed: Option<bool>) -> Value {
    let pin = xcode_host::read_pin(state_dir);
    // The pin as this call's `state_dir` has it; `resolve` reads the process's own.
    let resolution = xcode_host::resolve();
    let in_use = match &resolution.chosen {
        Ok(c) => json!({"dir": c.dir, "source": c.source.label(), "reason": c.reason}),
        Err(e) => json!({"error": e}),
    };
    let pin_state = pin.as_deref().map(|dir| {
        let c = xcode_host::candidate(dir, sim_apple_tooling::xcode::Source::Pinned);
        json!({"dir": dir, "exists": c.exists, "simulator_kit": c.simulator_kit, "version": c.version.map(|v| v.to_string())})
    });
    let mut out = json!({
        "pin": pin_state,
        "in_use": in_use,
        "state_file": xcode_host::pin_path(state_dir),
        "installed": xcode_host::installed().iter().map(|c| json!({
            "dir": c.dir, "version": c.version.map(|v| v.to_string()), "simulator_kit": c.simulator_kit,
        })).collect::<Vec<_>>(),
    });
    if let Some(changed) = changed {
        out["changed"] = json!(changed);
    }
    if std::env::var_os("DEVELOPER_DIR").is_some_and(|d| !d.is_empty()) && pin.is_some() {
        out["note"] = json!("DEVELOPER_DIR is set in this process and wins over the pin");
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn scratch(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("simee-tooling-xcode-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn pin_and_unpin_together_are_refused_and_neither_only_reads() {
        assert!(options(&json!({"developer_dir": "/x", "unpin": true})).is_err());
        assert_eq!(options(&json!({})).unwrap(), (None, false));
        assert!(!crate::tooling::xcode_sets(&json!({})));
        assert!(!crate::tooling::xcode_sets(&json!({"unpin": false})));
        assert!(crate::tooling::xcode_sets(&json!({"unpin": true})));
        assert!(crate::tooling::xcode_sets(&json!({"developer_dir": "/x"})));
    }

    #[cfg(unix)]
    #[test]
    fn a_pin_is_saved_reported_and_released() {
        let root = scratch("pin");
        let state = root.join("state");
        let app = root.join("Xcode-26.6.app");
        let kit = app.join("Contents/SharedFrameworks/SimulatorKit.framework");
        std::fs::create_dir_all(app.join("Contents/Developer")).unwrap();
        std::fs::create_dir_all(&kit).unwrap();
        std::fs::write(kit.join("SimulatorKit"), b"").unwrap();
        let dev = format!("{}/Contents/Developer", app.display());

        assert_eq!(xcode(&state, None, false).unwrap()["pin"], Value::Null);
        // The app path is accepted and saved as its developer directory.
        let r = xcode(&state, Some(app.to_str().unwrap()), false).unwrap();
        assert_eq!(
            (r["changed"].clone(), r["pin"]["dir"].clone(), r["pin"]["simulator_kit"].clone()),
            (json!(true), json!(dev), json!(true))
        );
        assert_eq!(xcode_host::read_pin(&state).as_deref(), Some(dev.as_str()));
        assert_eq!(xcode(&state, Some(&dev), false).unwrap()["changed"], json!(false));
        let r = xcode(&state, None, true).unwrap();
        assert_eq!((r["changed"].clone(), r["pin"].clone()), (json!(true), Value::Null));
        assert_eq!(xcode(&state, None, true).unwrap()["changed"], json!(false));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_target_that_is_not_a_usable_xcode_is_refused_and_nothing_is_saved() {
        let root = scratch("refuse");
        let state = root.join("state");
        let err = xcode(&state, Some("/nonexistent/Xcode.app"), false).unwrap_err();
        assert!(err.contains("doesn't exist"), "{err}");
        assert!(xcode(&state, Some("relative/Xcode.app"), false).unwrap_err().contains("absolute"));
        assert_eq!(xcode_host::read_pin(&state), None);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
