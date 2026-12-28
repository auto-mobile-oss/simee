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
use sim_audio::mic::{Play, Scope, Source};

use crate::params::str_param;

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

/// Whose microphone (`None`: the device's), and what it is set to (`None`: a read).
pub(crate) type MicCall<'a> = (Option<&'a str>, Option<(Source, Play)>);

/// `mic_source`'s parameters on iOS: whose microphone (`bundle_id`, else the device's), and its
/// source and play (`None`: a read).
pub(crate) fn mic_params(p: &Value) -> Result<MicCall<'_>, String> {
    let set = crate::mic_source::params(p)?;
    let bundle = str_param(p, "bundle_id");
    if let Some(id) = bundle {
        Scope::App(id).stem()?;
    }
    Ok((bundle, set))
}

/// What `bundle`'s microphone (`None`: the device's) is set to, in [`set_mic`]'s shape.
pub(crate) fn mic(data_dir: &Path, bundle: Option<&str>) -> Result<Value, String> {
    let (source, play) = sim_audio::mic::current(&sim_audio::mic::dir(data_dir), bundle.map_or(Scope::Device, Scope::App))?;
    Ok(mic_reply(bundle, &source, play))
}

fn mic_reply(bundle: Option<&str>, source: &Source, play: Play) -> Value {
    let mut reply = crate::mic_source::describe(source, play);
    reply["bundle_id"] = json!(bundle);
    reply
}

/// Sets the source of `bundle`'s microphone (`None`: every app's on the device without its own) on
/// the device whose data directory is `data_dir`, and answers what was set.
pub(crate) fn set_mic(data_dir: &Path, bundle: Option<&str>, source: &Source, play: Play) -> Result<Value, String> {
    let scope = bundle.map_or(Scope::Device, Scope::App);
    sim_audio::mic::set(&sim_audio::mic::dir(data_dir), scope, source, play)?;
    let mut reply = mic_reply(bundle, source, play);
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
        let (bundle, set) = mic_params(&tone).expect("params");
        let (source, play) = set.expect("a set");
        assert_eq!((bundle, &source), (None, &Source::Tone { hz: 660.0, gain: 0.5 }));
        assert_eq!(mic(&data, bundle).expect("read")["source"], "off");
        let reply = set_mic(&data, bundle, &source, play).expect("set");
        assert_eq!(mic(&data, bundle).expect("read")["hz"], 660.0);
        assert_eq!(reply["source"], "tone");
        assert_eq!(reply["hz"], 660.0);
        assert_eq!(reply["bundle_id"], Value::Null);
        assert!(reply["note"].as_str().is_some_and(|n| n.contains("relaunch")), "{reply}");
        assert!(!launch_env(&data, "com.example.any").is_empty());

        let silence = json!({"source": "silence", "bundle_id": "com.example.a"});
        let (bundle, set) = mic_params(&silence).expect("params");
        assert_eq!(set_mic(&data, bundle, &set.expect("a set").0, Play::default()).expect("set")["bundle_id"], "com.example.a");
        let off = json!({"source": "off"});
        let (bundle, set) = mic_params(&off).expect("params");
        set_mic(&data, bundle, &set.expect("a set").0, Play::default()).expect("off");
        assert!(launch_env(&data, "com.example.any").is_empty());
        assert!(!launch_env(&data, "com.example.a").is_empty());

        assert!(mic_params(&json!({"source": "tone", "bundle_id": "../x"})).expect_err("refused").contains("isn't a bundle id"));
        assert_eq!(mic_params(&json!({})), Ok((None, None)), "a read");
    }

    #[test]
    fn a_launch_gets_the_shims_environment_only_for_an_app_with_a_source() {
        let data = sim_core::scratch::Scratch::new("simee-app-shim-env");
        std::fs::create_dir_all(&data).expect("dir");
        assert!(launch_env(&data, "com.example.a").is_empty());
        let mic = sim_audio::mic::dir(&data);
        sim_audio::mic::set(&mic, Scope::App("com.example.a"), &Source::Silence, Play::default()).expect("set");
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
