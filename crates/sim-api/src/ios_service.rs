//! Which iOS methods connect to the simulator service (#409; the perf methods connect only to list
//! simulators when given a device name, #4544), as lists that build and are checked
//! on every host (#1612). `ios.rs`'s tests, on macOS, run each method against a fake service and
//! compare what connected with these lists, in the method table's order; the order and the names
//! are checked here, so a Linux host catches a list out of step before CI's macOS job does.

use sim_core::platform::Platform;

/// Methods that never connect to the simulator service, so no device set reaches them: host
/// and catalog methods, and streams and captures named by their id. In `METHODS`' order.
pub(crate) const NO_SERVICE: &[&str] = &[
    "help",
    "identity",
    "host",
    "devtools",
    "doctor",
    // The host's process table (#3085).
    "memory_sample",
    "form_factors",
    // The host's tools (#865): files and simctl in subprocesses, never the service.
    "tooling_inventory",
    "tooling_check",
    // Runtime stage and apply (#867): xcodebuild and simctl in subprocesses.
    "tooling_stage",
    "tooling_apply",
    "tooling_cleanup",
    // Disk use and its cleanup (#1495): every device set the inventory lists at once, so no
    // set param; links are read per set through `links`, a run removes through `delete` and
    // `tooling_cleanup` with each item's own set.
    "storage",
    "reclaim",
    "storage_mark",
    // Guided Apple setup (#1357): Homebrew, xcodes and xcodebuild in subprocesses.
    "tooling_setup_plan",
    "tooling_xcode",
    "tooling_setup",
    // Hold an iOS runtime build back, or a package: the lock file on the host (#863, #1980).
    "tooling_pin",
    "admission_check",
    // The 3D view's scene: state of this process (#156).
    "scene_get",
    // A scripted run of that scene: its steps are `scene_set` calls, and a run that touches a device goes through `fold` (#254).
    "scene_play",
    "scene_record",
    // The farm's ceiling: a file on the host (#207).
    "farm_ceiling",
    "device_lease",
    // Shapes drawn over a device's frames: a file on the host (#2525).
    "highlight",
    // The performance store: files on the host, keyed by device id (#664). A `device` given as a
    // name lists the simulators through the service to find its id (#4544); a UDID or none doesn't.
    "perf_series",
    "perf_watch",
    "perf_metrics",
    "perf_records",
    "perf_record",
    "perf_record_open",
    "perf_record_delete",
    "perf_record_query",
    "perf_record_compare",
    "mem_artifacts",
    "mem_artifact",
    "mem_artifact_delete",
    "perf_retention",
    "perf_check",
    "perf_baseline",
    "perf_baselines",
    // Named by its id: this process's traces and the store (#668).
    "trace_stop",
    "stream_status",
    "stream_stop",
    // Recordings named by their id, and the listing of what is on disk (#1040). (`record_stop`
    // with `device` looks the device up to name its takes, #1049, so it connects.)
    "record_track_append",
    "recordings",
    "recording",
    "recording_events",
    "recording_frame",
    "recording_attach",
    "recording_track_import",
    "recording_export",
    "recording_files",
    "recording_hold",
    "recording_release",
    "recording_delete",
    // Plan run records: files in the state directory (#3339).
    "plan_run",
    "plan_suite",
    "plan_list",
    "plan_status",
    "plan_runs",
    "plan_cancel",
    // The SDK channel's host end: this process's connections (#3338).
    "sdk_capabilities",
    "sdk_request",
    // A prototype spec as code, on the host (#2533).
    "prototype_export",
    // A prototype spec run in this process (#4061).
    "prototype_run",
    // Reads clip files and the benchmarks file (#3605).
    "demo_list",
    "demo_render",
    // A build on the host; the simulator it may name is only `xcodebuild`'s destination (#4784).
    "build_app",
    // What the next one needs, from this host and Apple (#6466).
    "host_app_setup",
    // The apps this process keeps running (#5838).
    "host_app_runs",
    "host_app_stop",
    // Pool files in the state directory and calls through the table (#3435).
    "pools",
    "pool_run",
    "pool_set",
    "pool_drain",
    "pool_delete",
    "requirement_resolve",
    "session_open",
    "session_close",
    "session_heartbeat",
    "session_token",
    "session_status",
    "session_watch",
    "device_incidents",
    "sessions",
    // The host's inspection CA: simee's state directory (#1372).
    "inspect_ca",
    "audio_capture_stop",
    // A WAV file on the host (#2952).
    "audio_transcribe",
    // Text to a WAV file on the host (#2950).
    "audio_synthesize",
    "camera_sources",
    // The 3D view's environment: a file on the host, keyed by device id (#1378).
    "environment",
];

/// Methods that connect only when the host runs a simulator (`devices_usage` names the running
/// ones), when a source is a device (`screenshot_compare` and `screen_compare` read files, or
/// capture `device`; `gym_check` reads a device only for a check that needs one), or when the call
/// names a device (`scene_set` resolves its `device` and `devices`): either way is right, as long as
/// a connection is on the call's set.
pub(crate) const WHEN_SIMULATORS_RUN: &[&str] =
    &["devices_usage", "scene_set", "farm_status", "ready", "screenshot_compare", "screen_compare", "gym_check"];

/// The iOS methods in `METHODS`' order: the order `ios.rs`'s tests meet them in.
fn ios_methods() -> Vec<&'static str> {
    crate::METHODS.iter().map(|(method, ..)| *method).filter(|m| crate::platforms(m).contains(&Platform::Ios)).collect()
}

/// What is wrong with `list` (named `name` in the messages) as a list of iOS methods in `METHODS`'
/// order, each problem with its fix; empty when nothing is.
fn problems(name: &str, list: &[&str]) -> Vec<String> {
    let ios = ios_methods();
    let at = |m: &str| ios.iter().position(|x| *x == m);
    let mut problems = Vec::new();
    for (i, m) in list.iter().enumerate() {
        if at(m).is_none() {
            problems.push(format!("{name}: `{m}` is not an iOS method in METHODS (methods.rs): remove it or fix its name"));
        } else if list[..i].contains(m) {
            problems.push(format!("{name}: `{m}` is listed twice: remove one"));
        }
    }
    let mut known: Vec<&str> = Vec::new();
    for m in list {
        if at(m).is_some() && !known.contains(m) {
            known.push(m);
        }
    }
    let mut ordered = known.clone();
    ordered.sort_by_key(|m| at(m));
    if let Some(i) = (0..known.len()).find(|&i| known[i] != ordered[i]) {
        let place = match i {
            0 => "to the top".to_owned(),
            _ => format!("to just after `{}`", ordered[i - 1]),
        };
        problems.push(format!(
            "{name} must follow METHODS' order (methods.rs), the order the macOS tests meet the methods in: move `{}` {place}",
            ordered[i]
        ));
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #1612: these lists are compared with the method table in order on macOS only; a host that
    /// can't run that comparison still checks the order and the names.
    #[test]
    fn the_lists_name_ios_methods_in_the_method_tables_order() {
        let found: Vec<String> = [("NO_SERVICE", NO_SERVICE), ("WHEN_SIMULATORS_RUN", WHEN_SIMULATORS_RUN)]
            .iter()
            .flat_map(|(name, list)| problems(name, list))
            .collect();
        assert!(found.is_empty(), "{}", found.join("\n"));
        assert!(!NO_SERVICE.iter().any(|m| WHEN_SIMULATORS_RUN.contains(m)), "a method is in one list or the other");
    }

    /// The failures say what to change: an entry appended out of order (#1606's `inspect_ca`), an
    /// unknown name, a repeat.
    #[test]
    fn each_problem_says_how_to_fix_it() {
        let mut appended: Vec<&str> = NO_SERVICE.iter().copied().filter(|m| *m != "inspect_ca").collect();
        appended.push("inspect_ca");
        assert_eq!(
            problems("NO_SERVICE", &appended),
            [
                "NO_SERVICE must follow METHODS' order (methods.rs), the order the macOS tests meet the methods in: move `inspect_ca` to just after `sessions`"
            ]
        );
        assert_eq!(
            problems("L", &["identity", "help"]),
            ["L must follow METHODS' order (methods.rs), the order the macOS tests meet the methods in: move `help` to the top"]
        );
        assert_eq!(
            problems("L", &["help", "no_such_method", "help"]),
            [
                "L: `no_such_method` is not an iOS method in METHODS (methods.rs): remove it or fix its name",
                "L: `help` is listed twice: remove one"
            ]
        );
        assert!(problems("L", &["help", "identity"]).is_empty());
    }

    /// #409: every iOS method that connects to the service says it takes `set`, so its MCP tool
    /// schema and `help` offer it (a `delete` without it, after a `create` in a farm's set, would
    /// delete a default-set device of that name). The ones that never connect don't.
    #[test]
    fn every_method_that_connects_declares_its_set() {
        let mut missing = Vec::new();
        for (method, params, _) in crate::METHODS {
            if !crate::platforms(method).contains(&Platform::Ios) {
                continue;
            }
            let schema = crate::input_schema(method).expect("schema");
            let set = &schema["properties"]["set"];
            if NO_SERVICE.contains(method) {
                assert!(set.is_null(), "`{method}` never connects, so it takes no set: {params}");
                continue;
            }
            if set.is_null() {
                missing.push(*method);
                continue;
            }
            assert_eq!(set["type"], "string", "{method}");
            let ios_only = crate::platforms(method) == [Platform::Ios];
            assert_eq!(set.get("description").is_some(), !ios_only, "`{method}`: `set` is iOS only where Android runs it too: {set}");
        }
        assert!(missing.is_empty(), "these iOS methods don't declare `set?`: {missing:?}");
    }
}
