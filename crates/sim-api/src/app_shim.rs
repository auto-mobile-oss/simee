//! simee's in-app shim (#2948): one library `launch` inserts into a user app for hooks that must run
//! in the app's own process, unlike the device-wide shims (`launchd_env`) every process loads.
//!
//! `native/app_shim.c` is built with the device's simulator SDK on first use (cached by source
//! hash, as the network shaper is) and carries one module per hook, each switched on by its own
//! environment. A launch inserts it only when some module applies to that app ([`launch_env`]), so
//! SpringBoard and the system's processes never load it. Modules so far:
//!
//! - mic (`mic_source`): the app's microphone input from a tone, a WAV file or silence
//!   ([`sim_audio::mic`]); apps launched with it follow later `mic_source` calls live.
//!
//! A new module (iOS haptics, #2954) adds its section to the C source and its environment to
//! [`launch_env`].

use std::path::Path;

use serde_json::{Value, json};
use sim_audio::mic::{Scope, Source};

use crate::params::{need_str, str_param};

/// The shim's C source, compiled on demand.
pub(crate) const SOURCE: &str = include_str!("../native/app_shim.c");
/// The cache name its builds get (`sim_netshape::c_dylib`).
pub(crate) const BUILD_NAME: &str = "app_shim";
/// What the build links: Core Audio, for the HAL calls the mic module wraps.
pub(crate) const BUILD_FLAGS: &[&str] = &["-framework", "CoreAudio"];

/// The environment a launch of `bundle` on the device whose data directory is `data_dir` adds for
/// the shim's modules: empty when none applies, and then the shim isn't inserted.
pub(crate) fn launch_env(data_dir: &Path, bundle: &str) -> Vec<(String, String)> {
    sim_audio::mic::launch_env(&sim_audio::mic::dir(data_dir), bundle).unwrap_or_default()
}

/// The shim's settings a running app carries (`var` reads its environment): the same variables
/// `launch` set, so a relaunch keeps every module the launch switched on. Empty for an app that
/// was launched without the shim.
pub(crate) fn carried_env<'a>(var: impl Fn(&str) -> Option<&'a str>) -> Vec<(String, String)> {
    match (var(sim_audio::mic::DIR_ENV), var(sim_audio::mic::BUNDLE_ENV)) {
        (Some(dir), Some(bundle)) => sim_audio::mic::shim_env(dir, bundle),
        _ => Vec::new(),
    }
}

/// `p`'s number `key`, if given (null is not given).
fn opt_number(p: &Value, key: &str) -> Result<Option<f64>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_f64().map(Some).ok_or_else(|| format!("`{key}` must be a number")),
    }
}

/// `mic_source`'s parameters: whose microphone (`bundle_id`, else the device's) and its source.
pub(crate) fn mic_params(p: &Value) -> Result<(Option<&str>, Source), String> {
    let source = Source::parse(need_str(p, "source")?, opt_number(p, "hz")?, opt_number(p, "gain")?, str_param(p, "path"))?;
    let bundle = str_param(p, "bundle_id");
    if let Some(id) = bundle {
        Scope::App(id).stem()?;
    }
    Ok((bundle, source))
}

/// Sets the source of `bundle`'s microphone (`None`: every app's on the device without its own) on
/// the device whose data directory is `data_dir`, and answers what was set.
pub(crate) fn set_mic(data_dir: &Path, bundle: Option<&str>, source: &Source) -> Result<Value, String> {
    let scope = bundle.map_or(Scope::Device, Scope::App);
    sim_audio::mic::set(&sim_audio::mic::dir(data_dir), scope, source)?;
    let mut reply = source.describe();
    reply["bundle_id"] = json!(bundle);
    let whose = if bundle.is_some() { "this app" } else { "every app on this device without a source of its own" };
    reply["note"] = json!(if *source == Source::Off {
        format!("{whose} has the host's input again (apps launched with a source follow at once)")
    } else {
        format!(
            "{whose} hears it when simee launches it (`launch`); an app launched with a source follows changes live, \
             one launched without needs a relaunch"
        )
    });
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn carried_env_is_the_launch_env_of_a_running_app() {
        let vars = [("SIMEE_APP_SHIM_MIC_DIR", "/d"), ("SIMEE_APP_SHIM_BUNDLE", "com.x"), ("HOME", "/h")];
        let find = |k: &str| vars.iter().find(|(n, _)| *n == k).map(|(_, v)| *v);
        assert_eq!(carried_env(find), sim_audio::mic::shim_env("/d", "com.x"));
        assert!(carried_env(|k| if k == "SIMEE_APP_SHIM_BUNDLE" { Some("com.x") } else { None }).is_empty());
        assert!(carried_env(|_| None).is_empty());
    }

    #[test]
    fn mic_source_sets_a_device_or_app_source_and_answers_it() {
        let data = sim_core::scratch::Scratch::new("simee-app-shim-mic");
        std::fs::create_dir_all(&data).expect("dir");
        let tone = json!({"source": "tone", "hz": 660});
        let (bundle, source) = mic_params(&tone).expect("params");
        assert_eq!((bundle, &source), (None, &Source::Tone { hz: 660.0, gain: 0.5 }));
        let reply = set_mic(&data, bundle, &source).expect("set");
        assert_eq!(reply["source"], "tone");
        assert_eq!(reply["hz"], 660.0);
        assert_eq!(reply["bundle_id"], Value::Null);
        assert!(reply["note"].as_str().is_some_and(|n| n.contains("relaunch")), "{reply}");
        assert!(!launch_env(&data, "com.example.any").is_empty());

        let silence = json!({"source": "silence", "bundle_id": "com.example.a"});
        let (bundle, source) = mic_params(&silence).expect("params");
        assert_eq!(set_mic(&data, bundle, &source).expect("set")["bundle_id"], "com.example.a");
        let off = json!({"source": "off"});
        let (bundle, off) = mic_params(&off).expect("params");
        set_mic(&data, bundle, &off).expect("off");
        assert!(launch_env(&data, "com.example.any").is_empty());
        assert!(!launch_env(&data, "com.example.a").is_empty());

        assert!(mic_params(&json!({"source": "tone", "hz": "loud"})).expect_err("refused").contains("`hz` must be a number"));
        assert!(mic_params(&json!({"source": "tone", "bundle_id": "../x"})).expect_err("refused").contains("isn't a bundle id"));
        assert!(mic_params(&json!({})).is_err());
    }

    #[test]
    fn a_launch_gets_the_shims_environment_only_for_an_app_with_a_source() {
        let data = sim_core::scratch::Scratch::new("simee-app-shim-env");
        std::fs::create_dir_all(&data).expect("dir");
        assert!(launch_env(&data, "com.example.a").is_empty());
        let mic = sim_audio::mic::dir(&data);
        sim_audio::mic::set(&mic, sim_audio::mic::Scope::App("com.example.a"), &sim_audio::mic::Source::Silence).expect("set");
        let env = launch_env(&data, "com.example.a");
        assert!(env.iter().any(|(k, v)| k == sim_audio::mic::DIR_ENV && Path::new(v) == mic), "{env:?}");
        assert!(launch_env(&data, "com.example.b").is_empty());
    }

    #[test]
    fn the_shim_is_built_with_the_hal_hooks_it_declares() {
        // The mic module wraps the HAL's IOProcs; every C entry point it needs is in the source.
        for hook in ["AudioDeviceCreateIOProcID", "AudioDeviceDestroyIOProcID", "AudioDeviceStart"] {
            assert!(SOURCE.contains(&format!("DYLD_INTERPOSE(simee_{hook}, {hook})")), "{hook}");
        }
        assert_eq!(BUILD_FLAGS, ["-framework", "CoreAudio"]);
    }
}
