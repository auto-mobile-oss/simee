//! A project's pinned settings (`[android.host.<class>]` in `simee.toml`, #6174) put on the options of a boot: `-project-file`'s, else
//! the file at or above the working directory. Only what no flag asked for and no environment variable decides is filled in.

use std::path::Path;

use sim_core::android_pins::{self, Pinned};
use sim_core::form_factor::FormFactor;
use sim_core::host_class::HostClass;

use crate::args::Opts;

/// The variables that decide a pinned key themselves.
const VARIABLES: [(&str, &str); 4] = [
    ("accel", "EMU_X86_BOARD"),
    ("accel", "EMU_X86_CPU"),
    ("renderer_source", "SIMEE_RENDERER_SOURCE"),
    ("external_memory", "EMU_RENDERER_FEATURES"),
];

/// The pins for this host, from the file `-project-file` names or the one at or above `cwd`.
pub fn find(opts: &Opts, cwd: Option<&Path>) -> Result<Option<Pinned>, String> {
    match (&opts.project_file, cwd) {
        (Some(file), _) => android_pins::read(file, HostClass::HOST),
        (None, Some(cwd)) => android_pins::read_from(cwd, HostClass::HOST),
        (None, None) => Ok(None),
    }
}

/// The directory to look from: none where simee started this emulator ([`android_pins::LOOKUP_VAR`], its value in `lookup`).
pub fn look_from(lookup: Option<&str>) -> Option<std::path::PathBuf> {
    if lookup == Some("off") { None } else { std::env::current_dir().ok() }
}

/// Fills `opts` in from `pinned` for a device of `form_factor`, `env` being the environment, and says which settings that decided:
/// `gpu = lavapipe`.
pub fn apply(opts: &mut Opts, pinned: &Pinned, form_factor: FormFactor, env: impl Fn(&str) -> Option<String>) -> Vec<String> {
    let pins = &pinned.pins;
    let mut used = Vec::new();
    for key in android_pins::KEYS {
        let Some(value) = pins.get(key).filter(|_| android_pins::applies(key, form_factor)) else { continue };
        let decided = VARIABLES.iter().filter(|(k, _)| *k == key).filter_map(|(_, var)| env(var)).any(|v| {
            // The features variable is about more than this setting.
            !v.is_empty() && (key != "external_memory" || v.contains("VulkanExternalMemoryMode:"))
        });
        if decided {
            continue;
        }
        let free = match key {
            "accel" => !opts.accel_named,
            "gpu" => opts.gpu.is_none() && opts.gpu_driver.is_none(),
            "renderer_source" => opts.renderer.is_none(),
            "huge_pages" => !opts.thp_named,
            "memory_mb" => opts.memory_mb.is_none(),
            "cores" => opts.cores.is_none(),
            _ => true,
        };
        if !free {
            continue;
        }
        match key {
            "accel" => opts.accel = pins.accel.as_deref().filter(|a| *a != "auto").map(|a| a == "on"),
            "gpu" => opts.gpu.clone_from(&pins.gpu),
            "renderer_source" => opts.renderer_source = pins.renderer_source.as_deref().and_then(|s| s.parse().ok()),
            "external_memory" => {
                opts.renderer_features = pins.external_memory.as_ref().map(|m| format!("VulkanExternalMemoryMode:{m}"));
            }
            "huge_pages" => opts.thp = pins.huge_pages,
            "memory_mb" => opts.memory_mb = pins.memory_mb,
            _ => opts.cores = pins.cores,
        }
        used.push(format!("{key} = {}", value.as_str().map_or_else(|| value.to_string(), str::to_owned)));
    }
    used
}

#[cfg(test)]
mod tests {
    use super::*;
    use sim_core::android_pins::Pins;

    fn pinned() -> Pinned {
        let pins = Pins {
            accel: Some("on".into()),
            gpu: Some("lavapipe".into()),
            renderer_source: Some("prebuilt".into()),
            external_memory: Some("DmaBuf".into()),
            huge_pages: Some(false),
            memory_mb: Some(3072),
            cores: Some(2),
        };
        Pinned { file: "/p/simee.toml".into(), pins }
    }

    fn opts(line: &str) -> Opts {
        crate::args::parse(line.split_whitespace().map(str::to_owned)).expect("parses")
    }

    #[test]
    fn a_pin_fills_in_what_nothing_else_asked_for() {
        let mut o = opts("-avd x");
        assert_eq!(apply(&mut o, &pinned(), FormFactor::Phone, |_| None).len(), android_pins::KEYS.len());
        assert_eq!(
            (o.accel, o.gpu.as_deref(), o.thp, o.memory_mb, o.cores),
            (Some(true), Some("lavapipe"), Some(false), Some(3072), Some(2))
        );
        assert_eq!(o.renderer_source, Some(emu_sdk::fork::Preference::Prebuilt));
        assert_eq!(o.renderer_features.as_deref(), Some("VulkanExternalMemoryMode:DmaBuf"));
    }

    #[test]
    fn a_flag_wins_over_the_pin_auto_included() {
        let mut o = opts("-avd x -accel auto -gpu auto -thp auto -memory 2048 -cores 6 -renderer /r");
        assert_eq!(apply(&mut o, &pinned(), FormFactor::Phone, |_| None), ["external_memory = DmaBuf"]);
        assert_eq!((o.accel, o.gpu.as_deref(), o.thp, o.memory_mb, o.cores), (None, Some("auto"), None, Some(2048), Some(6)));
        assert_eq!(o.renderer_source, None);
        let mut o = opts("-avd x -no-accel");
        apply(&mut o, &pinned(), FormFactor::Phone, |_| None);
        assert_eq!(o.accel, Some(false));
    }

    #[test]
    fn a_watch_keeps_the_memory_and_cores_of_its_avd() {
        let mut o = opts("-avd x");
        let used = apply(&mut o, &pinned(), FormFactor::Watch, |_| None);
        assert_eq!((o.memory_mb, o.cores, o.gpu.as_deref()), (None, None, Some("lavapipe")));
        assert_eq!(used.len(), android_pins::KEYS.len() - 2);
    }

    #[test]
    fn an_emulator_simee_started_looks_nowhere_by_itself() {
        assert_eq!(look_from(Some("off")), None);
        assert_eq!(look_from(None), std::env::current_dir().ok());
        assert_eq!(find(&opts("-avd x"), None), Ok(None));
    }

    #[test]
    fn an_environment_variable_wins_over_the_pin_for_its_own_setting() {
        let env = |set: &'static [(&str, &str)]| move |var: &str| set.iter().find(|(k, _)| *k == var).map(|(_, v)| (*v).to_owned());
        let has = |used: &[String], key: &str| used.iter().any(|u| u.starts_with(key));
        let used =
            apply(&mut opts("-avd x"), &pinned(), FormFactor::Phone, env(&[("SIMEE_RENDERER_SOURCE", "fork"), ("EMU_X86_CPU", "soft")]));
        assert!(!has(&used, "renderer_source") && !has(&used, "accel") && has(&used, "gpu"), "{used:?}");
        let used = apply(&mut opts("-avd x"), &pinned(), FormFactor::Phone, env(&[("EMU_RENDERER_FEATURES", "HostComposition:disabled")]));
        assert!(has(&used, "external_memory"), "another feature decides nothing here");
        let used = apply(
            &mut opts("-avd x"),
            &pinned(),
            FormFactor::Phone,
            env(&[("EMU_RENDERER_FEATURES", "VulkanExternalMemoryMode:OpaqueFd")]),
        );
        assert!(!has(&used, "external_memory"));
    }

    #[test]
    fn the_file_named_by_the_flag_wins_over_the_one_above_the_working_directory() {
        let dir = sim_core::scratch::Scratch::new("emu-pins");
        let class = HostClass::HOST;
        std::fs::create_dir_all(dir.join("a/b")).expect("mkdir");
        for (at, cores) in [("a/simee.toml", 3), ("other.toml", 5)] {
            std::fs::write(dir.join(at), format!("[android.host.{class}]\ncores = {cores}\n")).expect("write");
        }
        let found = |line: &str| find(&opts(line), Some(&dir.join("a/b")));
        if !class.boots_guests() {
            assert!(found("-avd x").is_err_and(|e| e.contains("simee.toml") && e.contains("cores")));
            return;
        }
        assert_eq!(found("-avd x").expect("reads").expect("pins").pins.cores, Some(3));
        let line = format!("-avd x -project-file {}", dir.join("other.toml").display());
        assert_eq!(found(&line).expect("reads").expect("pins").pins.cores, Some(5));
        std::fs::write(dir.join("a/simee.toml"), format!("[android.host.{class}]\ncore = 3\n")).expect("write");
        assert!(found("-avd x").is_err_and(|e| e.contains("simee.toml") && e.contains(&format!("android.host.{class}.core"))));
    }
}
