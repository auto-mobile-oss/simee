//! `tooling_sdk` (#3863, a slice of #2385): the Android SDK location setting every front end
//! shares. It is one folder in `<state dir>/android-sdk.json` (`sim_core::sdk_setting`);
//! `emu_avd::SdkChoice` weighs it after `ANDROID_HOME` and `ANDROID_SDK_ROOT`, before the standard
//! location. With no parameters the call reads; `path` saves a folder, `clear` removes it.

use std::path::Path;

use serde_json::{Value, json};
use sim_core::sdk_setting::{self, SdkSetting};

use crate::params::{opt_bool, str_param};

/// `path` and `clear`; naming both is refused.
pub(crate) fn options(p: &Value) -> Result<(Option<&str>, bool), String> {
    let clear = opt_bool(p, "clear")?.unwrap_or(false);
    let path = str_param(p, "path");
    if clear && path.is_some() {
        return Err("`path` saves the SDK location and `clear` removes it: give one".into());
    }
    Ok((path, clear))
}

/// Whether a `tooling_sdk` call changes anything: it names a `path` or clears.
pub fn sets(p: &Value) -> bool {
    options(p).map_or(true, |(path, clear)| path.is_some() || clear)
}

/// Reads the setting and the SDK in use, or saves or clears the setting first. The SDK in use is
/// the one this process's [`emu_avd::SdkChoice`] picks, so the answer includes the variables
/// that win over the setting.
pub fn sdk(state_dir: &Path, path: Option<&str>, clear: bool) -> Result<Value, String> {
    let file = sdk_setting::path(state_dir);
    let mut changed = None;
    if let Some(arg) = path {
        let folder = Path::new(arg);
        if !folder.is_absolute() {
            return Err(format!("{arg}: the SDK location must be an absolute path"));
        }
        if !folder.is_dir() {
            return Err(format!("{arg} isn't a directory"));
        }
        let was = sdk_setting::read(state_dir);
        sdk_setting::write(state_dir, folder).map_err(|e| format!("{}: {e}", file.display()))?;
        changed = Some(was != SdkSetting::Folder(folder.to_path_buf()));
    } else if clear {
        changed = Some(sdk_setting::clear(state_dir).map_err(|e| format!("{}: {e}", file.display()))?);
    }
    Ok(report(state_dir, changed))
}

fn report(state_dir: &Path, changed: Option<bool>) -> Value {
    let setting = sdk_setting::read(state_dir);
    let choice = emu_avd::SdkChoice::from_env_with(&setting);
    let (saved, problem) = match &setting {
        SdkSetting::Unset => (Value::Null, Value::Null),
        SdkSetting::Folder(p) => (json!({"path": p, "exists": p.is_dir()}), Value::Null),
        SdkSetting::Unreadable(why) => (Value::Null, json!(why)),
    };
    let mut out = json!({
        "setting": saved,
        "sdk_root": choice.root,
        "source": choice.source.label(),
        "warnings": choice.warnings,
        "state_file": sdk_setting::path(state_dir),
    });
    if !problem.is_null() {
        out["unreadable"] = problem;
    }
    if let Some(changed) = changed {
        out["changed"] = json!(changed);
    }
    if ["ANDROID_HOME", "ANDROID_SDK_ROOT"].iter().any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()))
        && !matches!(setting, SdkSetting::Unset)
    {
        out["note"] = json!("ANDROID_HOME or ANDROID_SDK_ROOT is set in this process and wins over the setting");
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn scratch(tag: &str) -> sim_core::scratch::Scratch {
        let d = sim_core::scratch::Scratch::new(&format!("simee-tooling-sdk-{tag}"));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn path_and_clear_together_are_refused_and_neither_only_reads() {
        assert!(options(&json!({"path": "/x", "clear": true})).is_err());
        assert!(!sets(&json!({})));
        assert!(sets(&json!({"path": "/x"})) && sets(&json!({"clear": true})));
        assert!(!sets(&json!({"clear": false})));
    }

    #[test]
    fn set_show_and_clear_against_a_state_directory() {
        let state = scratch("state");
        let sdk_dir = scratch("sdk");
        let shown = sdk(&state, None, false).unwrap();
        assert_eq!(shown["setting"], Value::Null);
        assert!(shown.get("changed").is_none());

        let set = sdk(&state, Some(sdk_dir.to_str().unwrap()), false).unwrap();
        assert_eq!(set["changed"], json!(true));
        assert_eq!(set["setting"]["path"], json!(sdk_dir.to_str().unwrap()));
        assert_eq!(set["setting"]["exists"], json!(true));
        assert_eq!(sdk_setting::read(&state), SdkSetting::Folder(sdk_dir.to_path_buf()));

        let again = sdk(&state, Some(sdk_dir.to_str().unwrap()), false).unwrap();
        assert_eq!(again["changed"], json!(false));
        assert_eq!(sdk(&state, None, false).unwrap()["setting"]["path"], json!(sdk_dir.to_str().unwrap()));

        let cleared = sdk(&state, None, true).unwrap();
        assert_eq!((cleared["changed"].clone(), cleared["setting"].clone()), (json!(true), Value::Null));
        assert_eq!(sdk(&state, None, true).unwrap()["changed"], json!(false));
        assert_eq!(sdk_setting::read(&state), SdkSetting::Unset);
    }

    #[test]
    fn the_source_names_the_setting_after_a_set_when_no_variable_is_set() {
        if ["ANDROID_HOME", "ANDROID_SDK_ROOT"].iter().any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty())) {
            return;
        }
        let state = scratch("source");
        let dir = scratch("source-sdk");
        let set = sdk(&state, Some(dir.to_str().unwrap()), false).unwrap();
        assert_eq!(set["source"], json!("simee's SDK location setting"));
        assert_eq!(set["sdk_root"], json!(dir.to_str().unwrap()));
        let cleared = sdk(&state, None, true).unwrap();
        assert_ne!(cleared["source"], json!("simee's SDK location setting"));
    }

    #[test]
    fn a_path_that_is_not_a_directory_or_not_absolute_is_refused_and_saves_nothing() {
        let state = scratch("refuse");
        let file = state.join("a-file");
        std::fs::write(&file, "x").unwrap();
        for bad in [file.to_str().unwrap(), "/nonexistent-simee-sdk-dir", "relative/dir"] {
            let e = sdk(&state, Some(bad), false).unwrap_err();
            assert!(e.contains(bad), "{e}");
        }
        assert_eq!(sdk_setting::read(&state), SdkSetting::Unset);
    }

    #[test]
    fn an_unreadable_file_is_reported_not_a_crash() {
        let state = scratch("bad");
        std::fs::write(sdk_setting::path(&state), "{nope").unwrap();
        let shown = sdk(&state, None, false).unwrap();
        assert!(shown["unreadable"].as_str().unwrap().contains("not valid JSON"), "{shown}");
        // Setting a folder repairs it.
        let dir = scratch("fix");
        assert!(sdk(&state, Some(dir.to_str().unwrap()), false).unwrap().get("unreadable").is_none());
    }
}
