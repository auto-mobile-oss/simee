//! JSON Schemas for the method table's parameters, for front ends that need to describe a method's
//! input (the MCP server's tool definitions).
//!
//! [`METHODS`] writes each method's parameters as a short grammar:
//!
//! ```text
//! device, x, y, hold_ms?, display?(main|carplay)      names; `?` optional; (a|b) choices
//! name, platform?(ios|android); iOS: device_type      `;` starts a platform's parameters
//! text? | base64?                                      `|` is "one of these"
//! device, level(0-100)                                 (a-b) is a range; (x) is the default
//! kind?("x")                                           a quoted (x) is the one choice, no default
//! ```
//!
//! [`input_schema`] reads that grammar, so a new method (or a new parameter on one) is described
//! the moment it is in the table. A parameter's type is written beside it (`points:objects`,
//! `hold_ms?:int`; see [`declared_type`]), else comes from [`param_type`], which knows each older
//! parameter name; a name neither knows has no `type` (anything goes) until one is given.

use serde_json::{Map, Value, json};

use crate::METHODS;

/// How a parameter name is typed in a schema.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Ty {
    Str,
    Num,
    Int,
    Bool,
    /// An object whose values are strings (an environment).
    StrMap,
    /// An object whose values are whole numbers (a limit per form factor).
    IntMap,
    /// Any object.
    Obj,
    /// An array of objects.
    Objects,
    /// An array of strings.
    Strings,
    /// An array of numbers.
    Numbers,
    /// A document given inline or by path: a string (a path or the text), an object or an array.
    Doc,
}

/// The type of the parameter `name` of `method`: the same for every method that takes it, bar the
/// few listed first (`stylus`'s `button` is the barrel button, `button`'s a name).
fn param_type(method: &str, name: &str) -> Option<Ty> {
    use Ty::*;
    Some(match name {
        // devtools (#3862): the panel (every other `panel` is a switch), the Console's filter.
        "panel" | "target" | "find" if method == "devtools" => Str,
        "touches" if method == "record_calls" => Bool,
        // recording_export (#6420): true, or how they look.
        "touches" if method == "recording_export" => Doc,
        // plan_run and record_calls (#5476): the folder of a recording's screens, and whether to check or write it.
        "screens" if matches!(method, "plan_run" | "record_calls") => Str,
        "screens_mode" if method == "plan_run" => Str,
        "regex" | "case" if method == "devtools" => Bool,
        "button" if method == "stylus" => Bool,
        // app_links (#2440): a state name or a verification code.
        "state" if method == "app_links" => Doc,
        // An app's lifecycle (#2442): the state waited for and the crash's signal are names.
        "state" if method == "wait_for_app_state" => Str,
        // The playback state waited for, and the stream a volume is of (#2520).
        "state" if method == "media_session" => Str,
        "stream" if method == "audio_volume" => Str,
        "signal" if method == "crash_app" => Str,
        // A number or a name (`TERM`, `SIGTERM`).
        "signal" => Doc,
        "kill" if method == "background_app" => Bool,
        // pinch, multi_touch and drag_path (#1176): drag_path's points are {x, y, duration_ms?}.
        "points" if method == "drag_path" => Objects,
        // A gesture aimed at an element (#4767): selectors, and how long to look and swipe for one.
        "selector" if method == "wait_for" => Obj,
        "for" if method == "wait_for" => Str,
        // A form (#4776): each field is {selector, value} or {selector, selected}.
        // fault_state (#2514): the kill profiles listed.
        "profiles" if method == "fault_state" => Bool,
        // integrity (#2514).
        "preset" if method == "integrity" => Str,
        "signals" if method == "integrity" => Obj,
        // pool_set (#2466): how far a member goes after a session.
        "reset" if method == "pool_set" => Str,
        "reset" if method == "integrity" => Bool,
        "fields" if method == "set_ui_state" => Objects,
        // An app's screens (#4035).
        "screen" if method == "navigate_to" => Str,
        "via" if method == "navigate_to" => Int,
        "max_interactions" | "reset_every" => Int,
        "strategy" => Str,
        "mode" if method == "explore" => Str,
        "reset" | "dry_run" if method == "explore" => Bool,
        // A foldable opened and closed over and over (#6421).
        "cycles" | "seed" if method == "fold_stress" => Int,
        "poll_ms" if method == "wait_for" => Int,
        "selector" | "container" | "look_for" if crate::by_selector::METHODS.contains(&method) => Obj,
        "search" if method == "apps" => Str,
        "search_ms" | "max_swipes" | "max_time_ms" | "max_unchanged_swipes" if crate::by_selector::METHODS.contains(&method) => Int,
        "ensure_checked" if method == "tap" => Bool,
        // drag_and_drop's press and target are {x, y}, or a selector.
        "from" | "to" if method == "drag_and_drop" => Obj,
        // iOS drag_and_drop (#1841): clear SpringBoard's icon-view pause so home-screen icons drag.
        "icon_drags" => Bool,
        // a11y_audit (#2114): audit the software keyboard's window too.
        "include_keyboard" => Bool,
        // mic_source (#2948): a tone's frequency in Hz and a source's gain, 1 for full scale.
        "hz" | "gain" => Num,
        // appearance (#2463): the host's light or dark instead of a mode.
        "follow_host" => Bool,
        "distance_start" | "distance_end" | "rotation_degrees" | "finger_spacing" | "distance" => Num,
        "fingers" | "release_hold_ms" => Int,
        // perf_* (#664): times are Unix ms.
        "from" | "to" if method.starts_with("perf_") => Int,
        // perf_record_query, perf_record_compare (#4120): a window in ms from the trace's start.
        "from_ms" | "to_ms" if method.starts_with("perf_record_") => Num,
        "depth" | "hang_ms" if method == "perf_record_query" => Int,
        "query" | "other" if method.starts_with("perf_record_") => Str,
        "metrics" => Strings,
        "last_s" | "step_s" | "raw_h" | "mid_d" | "long_d" => Int,
        "records_gb" => Num,
        // perf_check, perf_baseline, perf_baselines (#670)
        "budget" => Doc,
        "baseline" => Str,
        "tolerance" | "weight" | "max_host_load" => Num,
        "ttl_d" | "min_samples" => Int,
        "allow_inexact" => Bool,
        "replace" if method == "perf_baseline" => Bool,
        // widgets (#3050): a widget id from `list`; the provider's component.
        "id" if method == "widgets" => Int,
        "provider" if method == "widgets" => Str,
        "id" | "app" => Str,
        // Android's alias of `bundle_id` (#802), added by `input_schema` where Android reads one.
        "package" => Str,
        // act (#2115): a window id and the action's arguments; hit_test's display is an observe display id,
        // and observe's and watch's (#4476) an id too, or `active` or `all`.
        "window" if method == "act" => Int,
        "args" | "expect" if method == "act" => Obj,
        "display" if method == "observe" || method == "watch" => Doc,
        "display" if method == "hit_test" => Int,
        // observe (#4468): merge a `uiautomator dump`'s nodes into a window the reader couldn't read.
        "supplement" if method == "observe" => Bool,
        "stock_timeout_ms" if method == "observe" => Int,
        // observe (#4785): how many suggested actions to add.
        "suggest" if method == "observe" => Int,
        "devices" | "args" | "commands" => Strings,
        // prefs_*
        "store" | "cursor" => Str,
        "wait_ms" => Int,
        "stop" if method == "prefs_watch" || method == "watch" => Bool,
        // observe and watch on iOS (#2180, #2228): `assert` or `off` (`report`, its deprecated name) the
        // device's automation mode.
        "automation" if method == "observe" || method == "watch" => Str,
        "ops" => Objects,
        // db_* (#185); their `limit` is mem_*'s, below.
        "sql" => Str,
        // db_query's live view: a token an earlier read answered; install's (#3051) a switch.
        "if_changed" if method == "install" => Bool,
        "if_changed" => Str,
        "params" if method.starts_with("db_") => Obj,
        "snapshot" | "stop_app" | "core_data" => Bool,
        // mem_* (and launch's stack logging for them)
        "address" | "record" | "path_to" => Str,
        "raw" | "malloc_stack_logging" | "gc_first" | "details" | "retained" => Bool,
        // mem_* keeping a report, mem_artifact's content (#686)
        "save" | "content" => Bool,
        "limit" => Int,
        // launch's SwiftUI tracer, for ui_updates
        "ui_trace" | "settle_trace" | "nav_reader" => Bool,
        // type (#1120): put the guest clipboard back after a paste; empty the field first.
        "restore" if method == "device_resources" => Bool,
        "restore_clipboard" | "clear" => Bool,
        // iOS input (#1177): repair a dtuhidd input switch before sending.
        "repair" => Bool,
        // prototype (#3330): the spec (an object, JSON text or a path), the patch's ops, the host revision it builds on, an event cursor.
        "spec" => Doc,
        "patch" => Objects,
        "base_revision" | "after_sequence" | "advance_time_ms" => Int,
        "event" | "call" | "icon" if method == "prototype" => Str,
        // An asset's id, a color, and the template APK's path.
        "icon" | "icon_background" | "template" if method == "prototype_stamp" => Str,
        "data" | "outcome" if method == "prototype" => Obj,
        "assets" if matches!(method, "prototype" | "prototype_export" | "prototype_stamp") => Objects,
        // Its device media items (#4055): what to do, host files, a `/data` pointer.
        "files" if method == "prototype" => Strings,
        "into" if method == "prototype" => Str,
        "pin" if method == "prototype" => Bool,
        // Its mock backends (#2532): definitions by id; one's id and definition; a room and the frame said in it.
        "mock_backends" => Obj,
        "backend_id" | "room" if method == "prototype" => Str,
        "definition" | "frame" if method == "prototype" => Doc,
        // A device frame's id.
        "frame" if matches!(method, "prototype_export" | "prototype_run") => Str,
        "revision" if method == "prototype_export" => Int,
        // act, tap, swipe and plan_run (#4465, #4471): `wait_settled` is a switch or its settings; the retry a switch;
        // `system_alert_policy`'s `match` the buttons to press by an alert's text.
        "wait_settled" => Doc,
        // The alert mode (`off|report|allow|deny|allow_once`, from each method's row), on every input `act_around` wraps (#4785).
        "system_alerts" => Str,
        "retry_if_no_change" => Bool,
        "match" if method == "system_alert_policy" => Objects,
        // network_shape (#4769): what fails, for whom and how long.
        "fail" => Obj,
        // siri (#2486): the words said to Siri.
        "phrase" => Str,
        // select (#1120): what to extend the selection over, and by how many steps.
        "extent" => Str,
        // scene_record: where the video and frames go (an object, typed by `scene_output`), and what
        // the screen shows (a name or a recording; scene_render's is a recording)
        "output" if method == "scene_record" => Obj,
        "source" if matches!(method, "scene_record" | "scene_render") => Doc,
        // camera_* and boot's camera links (#323)
        "facing" | "source" | "kind" | "camera_back" | "camera_front" => Str,
        // ui_updates on Android (#743): the app's R8 mapping.txt on the host; the window and how
        // many nodes to list (#775)
        "mapping" => Str,
        "duration_s" => Num,
        "top" => Int,
        // ui_updates on iOS (#742): keep the raw .ag-trace or Instruments .trace with the record
        "keep_trace" => Bool,
        // ... and the trace's level 3 events: skips, and causes as classes (#733, #735)
        "skips" | "causes" if method == "ui_updates" => Bool,
        // ... and terminating an app that wasn't launched with the tracer, to launch it with it (#738)
        "relaunch" if method == "ui_updates" => Bool,
        // ... and the app build's dSYM on the host, for nodes' file and line (#734)
        "dsym" if method == "ui_updates" => Str,
        // link, unlink, links and link_status (docs/design/device-links.md)
        "link" | "companion" => Str,
        "active" => Bool,
        "ports" if method == "link" => Obj,
        "state" if method == "links" => Str,
        // boot, boot_many, create and clone's admission, and admission_check (#275)
        "admission" => Str,
        "admission_timeout_s" | "count" => Int,
        // scene_get and scene_set (#156): the 3D view's camera in degrees and a device's turn in quarters
        "view" => Str,
        "zoom" | "pan_x" | "pan_y" | "one_to_one" => Num,
        // ... and its lens (#2156): a focal length and focus distance in mm, a target by name, an f-number
        "lens_mm" | "focus_mm" | "f_number" => Num,
        "focus" if method == "scene_set" => Str,
        "flip" | "reset" => Bool,
        // status_bar: answer what it shows (#4751).
        "read" => Bool,
        "spin" => Int,
        // scene_describe and scene_render (#156): the slot in pixels, a foldable's drawn hinge in degrees.
        "width" | "height" if method.starts_with("scene_") => Int,
        "hinge" => Num,
        // scene_set's devices (`devices`, a list) and where one stands: millimeters on the floor plane (#156)
        "x_mm" | "z_mm" if method == "scene_set" => Num,
        // scene_set's studio light (#2157): {key?, fill?, rim?, key_yaw?, key_pitch?}
        "studio" if method == "scene_set" => Obj,
        "transparent" => Bool,
        "frame" if method == "scene_render" => Bool,
        // tap and swipe (#4470): the observe frame the coordinates came from, {epoch, seq} or "epoch:seq".
        "frame" if matches!(method, "tap" | "swipe") => Doc,
        "renderer" if method == "scene_render" => Str,
        // scene_set's curve for its change, and scene_render's moment in the last change (#2154)
        "ease" if method == "scene_set" => Str,
        "at_ms" if method == "scene_render" => Int,
        // scene_play (#254): a script inline, by name a demo, the row's devices
        "script" if method == "scene_play" || method == "scene_record" => Doc,
        "demo" => Str,
        "dry_run" | "stop" | "status" if method == "scene_play" || method == "scene_record" => Bool,
        // farm_ceiling (#207)
        "ceiling" => Int,
        "android" | "ios" | "android_vcpus" | "android_boots" | "ios_boots" if method == "farm_ceiling" => Int,
        "by_form_factor" if method == "farm_ceiling" => IntMap,
        "sleep_hold" => Str,
        // device_lease (#2461): the lease's holder, its ttl, and whether it outlives the connection.
        // Every method takes `owner` too: the holder a call acts as.
        "owner" => Str,
        "ttl_s" if method == "device_lease" => Num,
        "persist" if method == "device_lease" => Bool,
        "quiet_s" if method == "device_lease" => Num,
        // journal (#2462): reveal is below with the other secret-bearing flag; revert's point.
        "to_seq" if method == "journal_revert" => Int,
        // every iOS method's device set (#409)
        "set" => Str,
        // connections (#651): add the DNS lookups the device's NAT saw as rows of their own.
        "dns" if method == "connections" => Bool,
        // boot and settle on iOS (#2485): booted|ui.
        "ready" if method == "boot" || method == "settle" => Str,
        // park, unpark and boot_many's spares (#653)
        "ready" => Bool,
        "ready_timeout_s" | "park_spare" => Int,
        // golden_ensure and boot_many's clones of a golden (#1100)
        "clone_from" => Str,
        "rebuild" if method == "golden_ensure" => Bool,
        "on_unsettled" => Str,
        // Android's logs filters (#158)
        "tag" | "min_level" => Str,
        // logs' buffers and line pattern (#2477); its `since` is Unix ms (the Int below), `clear` a Bool.
        "buffer" | "regex" if method == "logs" => Str,
        // Android's kill and exec (#414)
        "force" => Bool,
        // shutdown's write-out of the guest's files (#5618)
        "sync" if matches!(method, "shutdown" | "shutdown_all") => Bool,
        "within_s" => Int,
        "max_bytes" => Int,
        // record_* and recordings (#1040): `video` is {fps?, max_size?, bitrate?}, `lease_s` seconds.
        "video" => Obj,
        "lease_s" | "max_duration_s" => Int,
        "lease_token" | "label" => Str,
        // record_ring and record_save (#1049): the window in seconds, the ring's byte budget.
        "seconds" if matches!(method, "record_ring" | "record_save") => Int,
        // profile_vm (#186): the window in seconds and the sampling rate in Hz, both whole.
        "seconds" | "rate" if method == "profile_vm" => Int,
        // audio_synthesize (#2950): words per minute, whole.
        "rate" if method == "audio_synthesize" => Int,
        // screenshot_compare and screen_compare (#3044): two sources, an observe frame, masks and the thresholds.
        "a" | "b" | "frame" if matches!(method, "screenshot_compare" | "screen_compare") => Str,
        "mask" if method == "screenshot_compare" => Objects,
        // A named baseline (#4772): `target` is an identifier or a rectangle.
        "mode" if method == "screenshot_compare" => Str,
        // CtrlProxy's input method (#2516).
        "keyboard_profile" => Str,
        "target" if method == "screenshot_compare" => Doc,
        "pixel_ratio" => Num,
        "requires" if method == "manufacturer_profile" => Strings,
        "mask_nodes" if method == "screenshot_compare" => Strings,
        "system_masks" | "keep_text" => Bool,
        "threshold" | "delta_e" if matches!(method, "screenshot_compare" | "screen_compare") => Num,
        // audio_wait (#2951): what to wait for, the tone's frequency, the level that is sound and the hold time.
        "until" if method == "audio_wait" => Str,
        "tone_hz" | "threshold_dbfs" if method == "audio_wait" => Num,
        "min_ms" if method == "audio_wait" => Int,
        "gap" if method == "screenshot_compare" => Int,
        "metric" if method == "screenshot_compare" => Str,
        // gym_check (#2563): a task file or inline checks, the episode's seed or recorded parameters, the agent's answer.
        "task" if method == "gym_check" => Str,
        "checks" if method == "gym_check" => Objects,
        "seed" if method == "gym_check" => Int,
        "params" if method == "gym_check" => Obj,
        "which" | "answer" if method == "gym_check" => Str,
        // plan_run (#3339): a plan's file or YAML, values for its placeholders, whether a failure captures; the run's id.
        "plan" if matches!(method, "plan_run" | "plan_runs") => Str,
        // plan_runs (#4777): which runs to list.
        "status" | "order" if method == "plan_runs" => Str,
        "days" if method == "plan_runs" => Int,
        "latest" if method == "plan_runs" => Bool,
        "params" if method == "plan_run" => Obj,
        "screenshots" if method == "plan_run" => Str,
        // plan_run and plan_suite (#4459): the element lookup from before AutoMobile's rules became the default.
        "exact" if matches!(method, "plan_run" | "plan_suite") => Bool,
        "run" if matches!(method, "plan_run" | "plan_status" | "plan_cancel") => Str,
        // plan_suite and plan_list (#4118): a directory of plans, which to run, and where the report goes.
        "dir" | "filter" | "suite" | "report" if matches!(method, "plan_suite" | "plan_list") => Str,
        "recursive" | "fail_fast" if matches!(method, "plan_suite" | "plan_list") => Bool,
        "params" if method == "plan_suite" => Obj,
        "screenshots" if method == "plan_suite" => Str,
        // build_app (#4784): the project, its tool and what each tool is told to build.
        "project" | "tool" | "target_os" | "configuration" | "scheme" | "simulator" | "derived_data" | "module" | "variant" | "target"
            if method == "build_app" =>
        {
            Str
        }
        "timeout_s" if method == "build_app" => Int,
        // host_app (#4487): the APK, its activity, the steps, and what a run may use and take.
        "apk" | "activity" | "system_image" | "from_device" if method == "host_app" => Str,
        "dry_run" if method == "host_app" => Bool,
        "steps" | "grant" if method == "host_app" => Strings,
        // prototype_run (#4061): one object with one key per step.
        "steps" if method == "prototype_run" => Objects,
        "strict" | "install" | "sandbox" | "animations" if method == "host_app" => Bool,
        "runtime" if matches!(method, "host_app" | "host_app_setup") => Str,
        "network" if method == "host_app" => Bool,
        "dns" | "network_shape" if method == "host_app" => Obj,
        "timeout_s" if method == "host_app" => Int,
        // host_test (#4486): the test and classpath files, the filter, the deadline and process count, the framework switch, the paths, the Gradle module.
        "tests" | "classpath" if method == "host_test" => Strings,
        "filter" | "system_image" | "project" | "module" | "task" | "cwd" if method == "host_test" => Str,
        "timeout_s" | "jobs" | "api" if method == "host_test" => Int,
        "framework" | "install" if method == "host_test" => Bool,
        // android_test (#5475): the two APKs, the filter, and how long a test may say nothing.
        "app_apk" | "test_apk" | "filter" if method == "android_test" => Str,
        "test_timeout_s" if method == "android_test" => Int,
        // demo_list (#3605): the clips' directory and the benchmarks file their captions are checked against.
        "dir" | "benchmarks" if method == "demo_list" => Str,
        // demo_render: the clip file, the video file, `draft` or `final`, and the benchmarks file.
        "clip" | "out" | "quality" | "benchmarks" if method == "demo_render" => Str,
        // pools, pool_run (#3435): a pool's name.
        "name" if matches!(method, "pools" | "pool_run") => Str,
        // pool_set, pool_drain, pool_delete (#2466): the settings, and the confirmations.
        "requirements" if method == "pool_set" => Obj,
        "candidates" if method == "pool_set" => Strings,
        "warm_min" | "max" | "idle_ttl_s" | "max_uses" | "quarantine_after" if method == "pool_set" => Int,
        "park" if method == "pool_set" => Bool,
        // session_open, session_close, session_heartbeat, sessions (#3434): the requirement, a one-shot client and
        // its idle window (#5119), a session's id, closed ones too.
        "requirements" if matches!(method, "session_open" | "requirement_resolve") => Obj,
        // Whether the open may make a device (#5918).
        "create" if matches!(method, "session_open" | "requirement_resolve") => Str,
        "one_shot" if method == "session_open" => Bool,
        "idle_s" if method == "session_open" => Int,
        // session_open's scoped MCP endpoint (#4282): {toolsets?, tools_disabled?, inline_token?}, served by `simee mcp --http`.
        "mcp" if method == "session_open" => Obj,
        // session_open's hosted device (#4122): the provider's name in providers.json.
        "provider" if method == "session_open" => Str,
        // session_open's artifact directory (#4283): {dir, capture?}.
        "artifacts" if method == "session_open" => Obj,
        "session" if matches!(method, "session_close" | "session_heartbeat" | "session_token" | "session_status" | "sessions") => Str,
        // session_token (#5506): what narrows the session's first token, and how long the new one lasts.
        "toolsets" | "tools_disabled" | "preauthorized" if method == "session_token" => Strings,
        "ttl_s" if method == "session_token" => Int,
        "inline_token" if method == "session_token" => Bool,
        "all" if method == "sessions" => Bool,
        // sdk_request (#3338): its object payload, a deadline in ms, one of the app's processes.
        "payload" if method == "sdk_request" => Obj,
        "timeout_ms" if method == "sdk_request" => Int,
        "process" if matches!(method, "sdk_request" | "sdk_capabilities") => Str,
        // touch_latency (#2521): how many inputs to time.
        "samples" if method == "touch_latency" => Int,
        "bytes" if method == "record_ring" => Int,
        "logs" if matches!(method, "record_ring" | "record_start") => Bool,
        // recording_events and recording_frame (#1050): a time is nanoseconds on the recording clock.
        "from_ns" | "to_ns" | "t_ns" => Int,
        // recording_motion (#6418): the two recordings, and how far apart they may be.
        "before" | "after" if method == "recording_motion" => Str,
        "tolerance_pt" if method == "recording_motion" => Num,
        "tolerance_ms" if method == "recording_motion" => Int,
        "q" | "track" => Str,
        "reverse" => Bool,
        // `reset`'s apps left alone (#2464); elsewhere a flag.
        "keep" if method == "reset" => Strings,
        // device_snapshot (#2511): the apps to save, and which halves.
        "apps" if method == "device_snapshot" => Strings,
        "app_data" | "settings" | "strict" if method == "device_snapshot" => Bool,
        // `reset` leaves the AutoMobile driver alone unless false (#3097).
        "keep_driver" => Bool,
        "keep" => Bool,
        // recording_attach (#1045): a perf record to take in, and the range it covers on the recording clock.
        "record_id" => Str,
        // recording_hold and record_start (#6298): how long a program holds a recording for its copy.
        "ttl_s" if method == "recording_hold" => Int,
        "hold_s" => Int,
        "t0_ns" | "t1_ns" => Int,
        // recording_export (#1069): `range` is {from_ns?, to_ns?}.
        "range" => Obj,
        "redact" => Bool,
        // recording_export: false refuses a file already at `path`.
        "replace" => Bool,
        // stream_* (#266)
        "whip_url" | "token" | "stream_id" => Str,
        "allow_plaintext" => Bool,
        "fps" | "max_size" | "bitrate" => Int,
        // screenshot's format (#200): png, jpeg, raw, hash; and JPEG's quality.
        "format" => Str,
        // window_mode (#2483): the task's id, the freeform rectangle (an object) and the split stage.
        "task" | "bounds" if method == "window_mode" => Doc,
        "side" if method == "window_mode" => Str,
        // app_ops and notification_policy (#2472): the op's name and the listener's component; the on/off fields.
        "op" | "listener" => Str,
        // notification_post (#2471): the notification's title.
        "title" if matches!(method, "notification" | "notification_post") => Str,
        // notification (#2471): part of a title or text, and the reply's text; notification_post's image file.
        "contains" | "reply" if method == "notification" => Str,
        "absent" | "unlock" if method == "notification" => Bool,
        "picture" | "importance" if method == "notification_post" => Str,
        // Its buttons: {label, intent}.
        "actions" if method == "notification_post" => Objects,
        "enabled" | "dnd_access" | "listener_access" => Bool,
        // getprop (#2474): the property names to read.
        "keys" if method == "getprop" => Strings,
        // wear (#2523): the surface's carousel-independent slot, and the watch's ambient state, surface and face.
        "slot" | "index" if method == "wear" => Int,
        "ambient" | "surface" | "watch_face" if method == "wear" => Str,
        // Two backends (#2428): auto|native|stock.
        "backend" => Str,
        // system and clock (#2446): do not disturb's filter, one scale for the three animations, the
        // screen-off timeout, and the clock's Unix time and signed offset in seconds.
        "dnd" => Doc,
        // a11y_audit (#672): the WCAG level (aa, aaa) and a region of the screen's pixels.
        "level" if method == "a11y_audit" => Str,
        "animation_scale" | "time_s" | "offset_s" => Num,
        "screen_timeout_ms" => Int,
        // settings (#2444): an Android user id or `current` (a number is taken too).
        "user" if method == "settings" || method == "content" => Doc,
        // content (#2476): the provider's URI, its query's columns, selection and order, a call's
        // method and argument, and an insert or update's column values.
        "uri" | "where" | "sort" | "method" | "arg" => Str,
        "projection" => Strings,
        "values" if method == "content" => Obj,
        // key on Android (#2437): a KEYCODE_* name or number, or a `+`-joined combination; the
        // modifiers held first; whether to hold it as a long press.
        "android_keycode" => Doc,
        // intent and app_links on Android (#2440): the intent's parts; the user and flags take a name or a number;
        // app_links' state is a name or a code.
        "component" => Str,
        // launch on Android (#2439): an activity of the package; whether to wait until the app is in
        // front. Its extras, flags and user are typed as intent's.
        "activity" => Str,
        "wait_foreground" => Bool,
        "categories" | "domains" => Strings,
        // open_url on iOS (#3052): where a universal link goes (auto, app).
        "route" => Str,
        // `open_url`'s answer to iOS's "Open in <app>?" (#4472).
        "accept_prompt" => Bool,
        // The URL carries a secret (#5518): `sim_core::redact::secret_url_field`'s methods.
        "secret" => Bool,
        // install's `user` is an id, `current` or `all`; intent's is a user spec of any shape.
        "user" if method == "jobs" => Int,
        "user" if method == "install" => Doc,
        "reset_data" | "allow_destructive_recovery" if method == "install" => Bool,
        "bundle" if method == "install" => Obj,
        "keep_data" if method == "uninstall" => Bool,
        "signing_sha256" => Strings,
        "flags" | "user" => Doc,
        "modifiers" => Strings,
        "long_press" => Bool,
        // connectivity (#2445): each toggle is on or off. `data` is a string for `cellular`'s registration.
        "data" | "wifi" | "bluetooth" | "nfc" | "airplane" | "location" if method == "connectivity" => Bool,
        // jobs (#2513): the id of the job to run now.
        "run" if method == "jobs" => Int,
        "run_worker" | "namespace" if method == "jobs" => Str,
        "workers" if method == "jobs" => Bool,
        // push_file and pull_file (#2475): host and device paths, and the APK switch.
        "host_path" | "device_path" => Str,
        "apks" if method == "pull_file" => Bool,
        // display_profile and rotate's lock (#2484).
        "cutout" | "nav_mode" | "oem" => Str,
        "force_dark" => Bool,
        // wake_and_unlock (#2450), screen_lock and biometric's Android enroll (#2473): the PIN, digits as a string (a
        // leading 0 is kept); screen_lock's `password` and `old` are strings too, and `none` clears the lock.
        "pin" if matches!(method, "wake_and_unlock" | "screen_lock" | "biometric") => Str,
        "password" | "old" | "pattern" if method == "screen_lock" => Str,
        "none" if method == "screen_lock" => Bool,
        // keystore (#2517): the KeyStore alias to delete.
        "alias" if method == "keystore" => Str,
        // keychain_items (#2518): which items, by their attributes.
        "class" | "account" | "server" | "group" if method == "keychain_items" => Str,
        "lock" if method == "rotate" => Bool,
        "user_rotation" => Int,
        "quality" => Int,
        // screenshot and contrast_check (#675): a color-vision simulation and its strength.
        "simulate" => Str,
        "severity" => Num,
        "input" if method == "car_start" => Str,
        // car_prepare (#3354): the directory of Android Auto's APKs, the languages wanted and the phone's density.
        "dir" | "density" if method == "car_prepare" => Str,
        "locales" if method == "car_prepare" => Strings,
        "input" | "own_encoder" => Bool,
        // car_start (#437)
        "resolution" => Str,
        "dpi" => Int,
        // ctrlproxy (#2458): the runner's .xctestrun, and the host port it serves on.
        "xctestrun" => Str,
        "apk" | "version" if method == "ctrlproxy" => Str,
        "port" if method == "ctrlproxy" => Int,
        // accessibility (#674): a size name or index, a filter name, and the on/off fields.
        "text_size" => Doc,
        "color_filter" => Str,
        "bold_text"
        | "increase_contrast"
        | "reduce_motion"
        | "reduce_transparency"
        | "invert"
        | "magnification"
        | "extra_dim"
        | "talkback"
        | "voiceover" => Bool,
        "headless" => Bool,
        "scope" if method == "observe" => Obj,
        "delete" | "window" | "device" | "platform" | "form_factor" | "name" | "device_type" | "runtime" | "system_image" | "path"
        | "url" | "bundle_id" | "change" | "text" | "base64" | "domain" | "key" | "language" | "uid" | "capture_id" | "program"
        | "command" | "predicate" | "last" | "preset" | "direction" | "gesture" | "button" | "phase" | "action" | "service" | "scope"
        | "display" | "coordinate_space" | "orientation" | "posture" | "mode" | "profile" | "type" | "time" | "data_network"
        | "wifi_mode" | "cellular_mode" | "operator" | "battery_state" | "environment" | "press" | "property" | "pattern"
        | "appearance" | "restore" | "to" | "from" | "existing" | "model" => Str,
        // keyboard_layout (#1244): a layout name, a Mac input source, `host` or `restore`; the
        // state a read answered, for a restore to put back exactly.
        "layout" => Str,
        "restore_to" => Obj,
        // location_route (#191): the route, its pace and the updates' interval.
        "gpx" | "kml" => Str,
        "points" => Doc,
        "speed" | "rate" => Num,
        "timestamps" | "loop" | "wait" => Bool,
        "interval_ms" | "delay_ms" => Int,
        // motion_trace (#191): the sensors to record, and the trace to replay.
        "sensors" => Strings,
        // app_export (#174): the parts to export (binary, data, prefs, external).
        "include" => Strings,
        "trace" => Doc,
        "csv" => Str,
        "hold_last" => Bool,
        "scale" | "x" | "y" | "z" | "x1" | "y1" | "x2" | "y2" | "to_x" | "to_y" | "latitude" | "longitude" | "delta" | "angle"
        | "passthrough" | "settle_cpu_pct" | "settle_window_s" | "cpu_pct" | "window_s" | "latency_ms" | "down_kbps" | "up_kbps"
        | "loss_pct" | "refresh_hz" => Num,
        "hold_ms"
        | "duration_ms"
        | "timeout_s"
        | "threshold_ms"
        | "settle_timeout_s"
        | "concurrency"
        | "first_port"
        | "usage"
        | "pid"
        | "ticks"
        | "pressure"
        | "level"
        | "wifi_bars"
        | "cellular_bars"
        | "battery_level"
        | "state"
        | "port_base"
        | "port_count"
        | "settle_ms"
        | "lines"
        | "clipboard_settle_ms" => Int,
        // signposts (#3305): its filters.
        "subsystem" | "category" if method == "signposts" => Str,
        // a11y_audit (#672): rule names, a baseline's name and how it is used, what fails the run.
        "rules" if method == "a11y_audit" => Strings,
        "fail_on" => Str,
        // a11y_tree (#671)
        "flat" | "interactive_only" => Bool,
        "max_nodes" => Int,
        // wait_idle (#114); after_input: wait for simee's last input's first frame first (#2738).
        "quiet_ms" | "timeout_ms" => Int,
        "after_input" => Bool,
        // wait_idle (#4477): what counts as still, frames or jank.
        "criterion" if method == "wait_idle" => Str,
        // launch (#4203): how long to watch an iOS app's new process.
        "wait_alive_ms" => Int,
        // startup_time (#166): starts to time (iOS also takes settle_ms and timeout_ms).
        "runs" => Int,
        "compilation" => Str,
        "drop_caches" | "fully_drawn" => Bool,
        // HTTPS inspection (#182): network_inspect's body limit, network_flows' cursor and one flow.
        "body_limit" | "since" | "seq" | "frames_after" => Int,
        // network_replay (#648): the seq of the flow to send again.
        "flow" => Int,
        "bodies" | "reveal" => Bool,
        // network_flows: a listing with its log window, and the host and process to keep.
        "page" if method == "network_flows" => Bool,
        "host" | "process" | "status" if matches!(method, "network_flows" | "network_stats") => Str,
        "min_ms" if matches!(method, "network_flows" | "network_stats") => Int,
        "min_requests" if method == "network_stats" => Int,
        // network_mock (#708): a rules file the proxy follows.
        "file" => Str,
        // network_release (#709): what to change when it lets a held request or response go.
        "edit" => Obj,
        // network_inspect on Android without root: "manual" (#873).
        "trust" => Str,
        // Trusted CAs (#685): cert_install's certificate and cert_remove's fingerprint.
        "pem" | "fingerprint" => Str,
        "screenshot" => Bool,
        // fold on an iPhone Duo (#883): how the hinge moves.
        "motion" | "band" => Str,
        // rotate on an iPhone Duo (#3055): the hinge relay or a sweep.
        "via" if matches!(method, "rotate" | "screen_reader_nav") => Str,
        "duration" => Num,
        "booted" | "companions" | "on" | "suppressed" | "undo" | "shaped" | "settle" | "settle_foreground" | "audio" | "mute" | "sizes"
        | "offline" | "proxy" | "face" | "foreground" | "eraser" | "folded" | "continuous" | "restart" | "stream" | "stop_stream"
        | "all" | "allow_mismatch" | "fresh" | "bytes" => Bool,
        // install on Android (#2441).
        "downgrade" | "grant_all" | "test" => Bool,
        // iOS points in the framebuffer's pixels as stored, not upright (#943).
        "panel" => Bool,
        // The Android file methods' opt-ins: `adb root` and `pm clear`.
        "root" | "pm_clear" => Bool,
        // keyboard (#2436): hide the software keyboard first.
        "hide" => Bool,
        "env" => StrMap,
        "payload" | "region" => Obj,
        // Android notify and biometric (#419)
        "extras" => Obj,
        "finger_id" => Int,
        // The console's hardware controls (#160)
        "charging" | "ac" | "present" => Bool,
        "status" | "health" | "voice" | "data" | "number" => Str,
        "rssi" => Int,
        // port_reverse (#168): TCP ports.
        "device_port" | "host_port" => Int,
        // fault (#165): an app standby bucket, `am send-trim-memory`'s level, the space storage_fill leaves.
        "bucket" | "trim_level" => Str,
        // fault (#2514): the MiB memory_pressure holds (`profile` is typed with boot's).
        "mb" => Int,
        // locale (#164): which of language, locale, app_language, time_zone and rtl.
        "setting" => Str,
        // add_media (#163): the host files, and Android's album under /sdcard/DCIM.
        "paths" => Strings,
        "album" => Str,
        // add_files (#3047): downloads or documents.
        "location" if method == "add_files" => Str,
        // add_files on iOS (#5589): photos, videos and other files too.
        "any_type" => Bool,
        "free_mib" => Int,
        // emu's memory report (#776): the balloon's target.
        "target_mib" => Int,
        // boot, boot_many and park on Android (#2719): a balloon, and what it holds.
        "balloon" => Bool,
        "balloon_mib" => Int,
        // boot and create on Android (#2515): hardware options.
        "cold" | "wipe_data" => Bool,
        "gpu" | "lcd" => Str,
        "memory_mb" | "ram_mb" | "heap_mb" | "cores" | "disk_mb" => Int,
        // boot and boot_many on Android without KVM (#4837): yes, no or ask.
        "lower_memory" => Str,
        "intensity" => Num,
        // environment (#1378)
        "time_of_day" | "brightness" | "heading" | "cloud_cover" | "tilt" | "roll" => Num,
        "weather" | "coating" | "render_quality" => Str,
        // environment's jogging (#1383)
        "cadence" | "motion_time" => Num,
        "hold" => Str,
        "paused" => Bool,
        // highlight (#2525): the shapes, how long they stay, whether they add to or replace what shows.
        "shapes" if method == "highlight" => Objects,
        "ttl_ms" if method == "highlight" => Int,
        "append" if method == "highlight" => Bool,
        "highlights" if method == "screenshot" => Bool,
        // Device settings (#4779): light Doze, the clock back on the host's time, no simulated location.
        "light" if method == "fault" => Bool,
        "host" if method == "clock" => Bool,
        // record_track_append and recording_track_import (#6296): a client's own rows on a recording.
        "rows" => Objects,
        "color" | "batch" | "clock" if matches!(method, "record_track_append" | "recording_track_import") => Str,
        // swipe's way back and its place along an edge (#4781).
        "return" if method == "swipe" => Bool,
        "return_pause_ms" | "return_speed" | "inset" | "at" if method == "swipe" => Num,
        // Part of the screen (#4778): a rectangle or a selector; what of the tree to keep.
        "crop" if method == "screenshot" => Obj,
        "padding" if method == "screenshot" => Int,
        // device_finish (#1471)
        "finish" | "body" => Str,
        "polarized" => Bool,
        "values" => Numbers,
        // seed (#2512): records per section, and the tag they carry.
        "contacts" | "calendar" | "call_log" | "sms_inbox" => Objects,
        "namespace" if method == "seed" => Str,
        // device_resources (#2519): group name to on or off.
        "resources" => Obj,
        // network_mock's compare-and-set (#1209): the rules the new list was built from.
        "rules" | "expect" => Objects,
        // tooling_policy and tooling_pin (#863)
        "download" | "apply" | "lock" | "item" => Str,
        "snapshot_lock" | "unpin" => Bool,
        // tooling_xcode (#866); `action`, `limit`, `refresh` and `dry_run` are typed below (#3662)
        "developer_dir" => Str,
        "version" | "prepare" if method == "tooling_xcode" => Str,
        // Its install (#3662): the .xip or a folder with it, the digest it must have, where the app goes, simee's pin.
        // `from`, the .xip's address, is typed above.
        "xip" | "dir" if method == "tooling_xcode" => Str,
        "xip_sha256" if method == "tooling_xcode" || method.starts_with("tooling_setup") => Str,
        "pin" if method == "tooling_xcode" => Bool,
        "prerelease" => Bool,
        // tooling_check (#860)
        "refresh" => Bool,
        "channel" => Str,
        // tooling_stage, tooling_apply and tooling_rollback (#862)
        "items" => Strings,
        // The tooling methods' simulator OSes (#6185)
        "os" => Strings,
        "when" => Str,
        // tooling_images (#3673): short image names (`36`, `36/play`)
        "images" => Strings,
        // tooling_stage on iOS (#3663): a shared runtime cache, a directory, an https mirror or `s3://bucket/prefix`
        "cache" => Str,
        // tooling_stage on iOS (#6104): store what was fetched in that cache
        "cache_write" => Bool,
        // tooling_install (#2374): the system image's API level and ABI (`tag` is the logs' one)
        "api" => Doc,
        "abi" => Str,
        "wait_secs" => Int,
        "confirm" => Bool,
        // doctor (#6174)
        "recommend" => Bool,
        // boot, boot_many and doctor (#6174): the file with the project's pinned settings
        "project_file" => Str,
        // host_app_setup (#6466)
        "renderer" if method == "host_app_setup" => Bool,
        // tooling_install and create (#3029): the caller accepts the license of what is downloaded
        "accept_android_sdk_license" => Bool,
        // create (#2374): install a missing system image first; boot the new device
        "install" | "boot" if method == "create" => Bool,
        // tooling_apply {platform: ios} (#867)
        "prewarm" => Bool,
        // tooling_cleanup (#864)
        "dry_run" | "overwrite" | "compact" | "include_devices" | "all_devices" | "confirm_all_devices" => Bool,
        "older_than_days" => Int,
        "plan_token" => Str,
        "only" => Strings,
        // storage, reclaim and storage_mark (#1495)
        "kinds" => Strings,
        "unused_days" => Int,
        "orphaned" | "broken" | "errors" | "full" => Bool,
        // reclaim's trim (#2751)
        "trim" if method == "reclaim" => Bool,
        // reclaim's dedupe (#2750)
        "dedupe" if method == "reclaim" => Bool,
        "created_by" => Str,
        // tooling_setup_plan and tooling_setup (#1357, #6016)
        "try_sudo" if matches!(method, "tooling_setup" | "tooling_setup_plan") => Bool,
        "xcode" => Str,
        "runtimes" => Strings,
        // runtimes (#2379): the fix for each unavailable one.
        "explain" if matches!(method, "runtimes" | "runtimes_partial") => Bool,
        "brief" if matches!(method, "devices" | "devices_partial") => Bool,
        "select" if method.starts_with("tooling_setup") || method == "tooling_xcode" || method == "focus_navigate" => Bool,
        // focus_navigate (#2522): the element to focus, and the most presses.
        "content_desc" | "resource_id" | "element_id" if method == "focus_navigate" => Str,
        "max_steps" => Int,
        // vision (#1134): head turns in degrees, moves in meters.
        "yaw" | "pitch" | "dx" | "dy" | "dz" => Num,
        _ => return None,
    })
}

/// The type a method's grammar writes beside a parameter (`points:objects`), so a type is declared
/// by the method that introduces it and not in [`param_type`]'s one list (#4292).
fn declared_type(word: &str) -> Option<Ty> {
    Some(match word {
        "str" => Ty::Str,
        "num" => Ty::Num,
        "int" => Ty::Int,
        "bool" => Ty::Bool,
        "map" => Ty::StrMap,
        "obj" => Ty::Obj,
        "objects" => Ty::Objects,
        "strings" => Ty::Strings,
        "numbers" => Ty::Numbers,
        "doc" => Ty::Doc,
        _ => return None,
    })
}

/// One parameter read from a method's grammar.
struct Param {
    name: String,
    optional: bool,
    /// The choices in `name(a|b)`, as JSON values.
    choices: Vec<Value>,
    /// `name(0-100)`.
    range: Option<(i64, i64)>,
    /// `name?(true)`: the one value in parentheses.
    default: Option<Value>,
    /// Other text in the parentheses, as a note.
    note: Option<String>,
    /// `iOS` or `Android`, from the section it was written in.
    only: Option<&'static str>,
    /// The type written beside the name, `name?:int`: it beats `param_type`.
    declared: Option<Ty>,
}

/// Splits `s` at every `sep` that isn't inside brackets, braces, parentheses or quotes.
fn split_top(s: &str, sep: char) -> Vec<&str> {
    let (mut parts, mut depth, mut quoted, mut start) = (Vec::new(), 0i32, false, 0);
    for (i, c) in s.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '(' | '[' | '{' if !quoted => depth += 1,
            ')' | ']' | '}' if !quoted => depth -= 1,
            c if c == sep && depth == 0 && !quoted => {
                parts.push(&s[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&s[start..]);
    parts
}

/// A choice or default written in the grammar: `true`, a number, `"quoted"` or a bare word.
fn literal(s: &str) -> Value {
    let s = s.trim();
    match s {
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        _ => match s.parse::<i64>() {
            Ok(n) => Value::from(n),
            Err(_) => Value::String(s.trim_matches('"').to_owned()),
        },
    }
}

/// Whether `s` is a plain choice: a word, a number or a quoted word (`landscape-right`, `"boot"`).
fn is_choice(s: &str) -> bool {
    let s = s.trim().trim_matches('"');
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// One alternative of an item: `name`, `name?`, `name(a|b)`, `name?(x)`. Literals such as
/// `"default"` and anything that isn't a name are skipped.
fn parse_atom(atom: &str, only: Option<&'static str>) -> Option<Param> {
    let atom = atom.trim();
    let name_end = atom.find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')).unwrap_or(atom.len());
    let name = &atom[..name_end];
    if name.is_empty() || !name.starts_with(|c: char| c.is_ascii_lowercase()) {
        return None;
    }
    let mut rest = atom[name_end..].trim_start();
    let optional = rest.starts_with('?');
    rest = rest.trim_start_matches('?').trim_start();
    let declared = rest.strip_prefix(':').and_then(|r| {
        let word = &r[..r.find(|c: char| !c.is_ascii_lowercase()).unwrap_or(r.len())];
        rest = &r[word.len()..];
        declared_type(word)
    });
    let mut param = Param { name: name.to_owned(), optional, choices: Vec::new(), range: None, default: None, note: None, only, declared };
    if let Some(inner) = rest.strip_prefix('(').and_then(|r| r.rfind(')').map(|end| &r[..end])) {
        // `(a|b|c; iOS)`: the choices, then a note on where they apply.
        let (body, tail) = inner.split_once(';').map_or((inner, None), |(b, t)| (b, Some(t.trim())));
        let alts: Vec<&str> = body.split('|').collect();
        let range = body.split_once('-').and_then(|(a, b)| Some((a.trim().parse::<i64>().ok()?, b.trim().parse::<i64>().ok()?)));
        if let Some(range) = range {
            param.range = Some(range);
        } else if alts.len() > 1 && alts.iter().all(|a| is_choice(a)) {
            param.choices = alts.iter().map(|a| literal(a)).collect();
        } else if alts.len() == 1 && is_choice(body) && !body.trim().starts_with('.') {
            // `timeout_s?(600)` is a default; `name(slim)`, with no `?`, is the one choice there is,
            // and so is `kind?("x")`, quoted: optional, with nothing applied when left out.
            if optional && !body.trim().starts_with('"') {
                param.default = Some(literal(body));
            } else {
                param.choices = vec![literal(body)];
            }
        } else if !body.trim().is_empty() && !body.trim_start().starts_with(['[', '{']) {
            param.note = Some(inner.trim().to_owned());
        }
        if let Some(tail) = tail.filter(|_| param.note.is_none() && !param.choices.is_empty()) {
            param.note = Some(tail.to_owned());
        }
    }
    Some(param)
}

/// Every parameter of a method's grammar, with whether it is required, and the groups of
/// alternatives of which the method wants one (`ticks | delta`; JSON Schema can't say so without
/// `anyOf` at the top, which tool clients refuse, so a group's members are each optional in the
/// schema and say which others they go with).
fn parse(spec: &str) -> (Vec<(Param, bool)>, Vec<Vec<String>>) {
    let mut out: Vec<(Param, bool)> = Vec::new();
    let mut groups: Vec<Vec<String>> = Vec::new();
    for (i, section) in split_top(spec, ';').into_iter().enumerate() {
        let section = section.trim();
        let (only, section) = if let Some(rest) = section.strip_prefix("iOS:") {
            (Some("iOS"), rest)
        } else if let Some(rest) = section.strip_prefix("Android:") {
            (Some("Android"), rest)
        } else {
            (None, section)
        };
        for item in split_top(section, ',') {
            let alts = split_top(item, '|');
            let parsed: Vec<Param> = alts.iter().filter_map(|atom| parse_atom(atom, only)).collect();
            // Alternatives are names to choose between; a quoted word beside one name is a value it may take.
            let one_of = parsed.len() > 1;
            if one_of && i == 0 && only.is_none() && parsed.iter().all(|p| !p.optional) {
                groups.push(parsed.iter().map(|p| p.name.clone()).collect());
            }
            for param in parsed {
                // Required: written without `?` or a default, alone, in the section every device reads.
                let required = !param.optional && param.default.is_none() && !one_of && i == 0 && only.is_none();
                match out.iter_mut().find(|(p, _)| p.name == param.name) {
                    Some((_, was_required)) => *was_required &= required,
                    None => out.push((param, required)),
                }
            }
        }
    }
    (out, groups)
}

/// The groups of alternatives of which `method` wants one of each (`console`'s `command | commands`).
#[cfg(test)]
pub(crate) fn one_of(method: &str) -> Vec<Vec<String>> {
    METHODS.iter().find(|(name, ..)| *name == method).map(|(_, spec, _)| parse(spec).1).unwrap_or_default()
}

/// Parameters a method takes that its grammar can't write as a list of names (`xr`'s actions each
/// read different ones).
const IRREGULAR: &[(&str, &[&str])] = &[
    ("xr", &["x", "y", "z", "environment", "passthrough", "mode", "phase", "press", "gesture"]),
    ("vision", &["x", "y", "phase", "yaw", "pitch", "dx", "dy", "dz"]),
];

/// Methods whose grammar writes alternative forms with shared names (`touchpad`: a touch is `x, y`,
/// a swipe adds `to_x, to_y`), which a per-name reading can't tell apart: the parameters every
/// form needs.
const REQUIRED: &[(&str, &[&str])] = &[("touchpad", &["device", "x", "y"]), ("pointer", &["device", "x", "y"])];

/// What `bundle_id` and its alias `package` say on a method Android devices take (#802): the
/// Android dispatcher reads `package` as `bundle_id` and refuses both at once.
const PACKAGE_ALIAS: &str = "Android: or `package`";

/// The JSON Schema (an object schema) of `method`'s parameters, or `None` for a name that isn't in
/// [`METHODS`]. Choices, ranges and defaults become `enum`, `minimum`/`maximum` and `default`;
/// parameters only one platform reads say so in their `description`.
pub fn input_schema(method: &str) -> Option<Value> {
    let (_, spec, _) = METHODS.iter().find(|(name, ..)| *name == method)?;
    let mut properties = Map::new();
    let mut required = Vec::new();
    let (mut params, groups) = parse(spec);
    for name in IRREGULAR.iter().filter(|(m, _)| *m == method).flat_map(|(_, names)| names.iter()) {
        if !params.iter().any(|(p, _)| p.name == *name) {
            let param = Param {
                name: (*name).to_owned(),
                optional: true,
                choices: vec![],
                range: None,
                default: None,
                note: None,
                only: None,
                declared: None,
            };
            params.push((param, false));
        }
    }
    let fixed = REQUIRED.iter().find(|(m, _)| *m == method).map(|(_, names)| *names);
    for (param, mut is_required) in params {
        if let Some(names) = fixed {
            is_required = names.contains(&param.name.as_str());
        }
        if is_required {
            required.push(Value::String(param.name.clone()));
        }
        let mut prop = property(method, &param);
        if let Some(group) = groups.iter().find(|g| g.contains(&param.name)) {
            let names: Vec<String> = group.iter().map(|n| format!("`{n}`")).collect();
            let note = format!("give one of {}", names.join(", "));
            prop["description"] = match prop["description"].as_str() {
                Some(text) => format!("{text}; {note}").into(),
                None => note.into(),
            };
        }
        properties.insert(param.name.clone(), prop);
    }
    // An iOS-only `bundle_id` (`open_url`'s, for `route: app`) has no Android alias to name.
    let ios_only = properties.get("bundle_id").and_then(|b| b["description"].as_str()).is_some_and(|d| d.contains("iOS only"));
    if properties.contains_key("bundle_id")
        && !ios_only
        && crate::methods::platforms(method).contains(&sim_core::platform::Platform::Android)
    {
        if let Some(Value::Object(prop)) = properties.get_mut("bundle_id") {
            let text = match prop.get("description").and_then(Value::as_str) {
                Some(text) => format!("{text}; {}", PACKAGE_ALIAS),
                None => PACKAGE_ALIAS.to_owned(),
            };
            prop.insert("description".into(), text.into());
        }
        properties.insert("package".into(), json!({"type": "string"}));
    }
    // `device` is looked up across both platforms; `platform` picks one when a name is both an iOS
    // device and an AVD (docs/api.md). `create`'s `device` is a hardware profile, not a lookup.
    if method != "create" && properties.contains_key("device") && !properties.contains_key("platform") {
        // No description: it is on every device tool, and every agent reads the list each turn.
        properties.insert("platform".into(), json!({"type": "string", "enum": ["ios", "android"]}));
    }
    let mut schema = json!({"type": "object", "properties": properties});
    if !required.is_empty() {
        schema["required"] = Value::Array(required);
    }
    Some(schema)
}

/// Keys any call may carry: the front end's `--set` and `--owner`, the lease and backend gates'
/// own, the device lookup's `platform` (`input_schema` adds it where `device` is taken), and
/// `recording_hint`, which any call may carry (`failure`, #4119).
const CROSS_CUTTING: &[&str] = &["set", "owner", "backend", "platform", crate::PASSIVE, crate::failure::RECORDING_HINT];

/// Keys a method's dispatcher reads or refuses itself, which its grammar leaves out: internal
/// ones (`info`'s `abis`, which lookups inside simee set to skip an adb call; `ime`'s `default`, a
/// revert's), or ones refused with a reason that says what to do instead (a `boot_many` option
/// given to `boot`, `app` where Android's name is `bundle_id`). Left to the dispatcher.
const OWN_REFUSAL: &[(&str, &[&str])] = &[
    ("info", &["abis"]),
    ("ime", &["default"]),
    ("alarms", &["fire"]),
    ("boot", &["park_spare"]),
    ("boot_many", &["cold", "wipe_data", "gpu", "memory_mb", "cores"]),
    ("button", &["display"]),
    ("mem_meminfo", &["app"]),
    ("prefs_read", &["app"]),
    ("session_open", &["ttl_s", crate::WITHIN]),
    ("requirement_resolve", &[crate::WITHIN]),
    ("plan_runs", &[crate::WITHIN]),
    ("prototype_export", &[crate::WITHIN]),
    ("farm_status", &[crate::WITHIN]),
    ("recording", &[crate::UNCOUNTED]),
];

/// Refuses a parameter `method` doesn't take, with the closest one it does (`devicee` for `device`),
/// instead of running with it ignored (#4204). A key given as `null` is not given: front ends send
/// every flag they have, set or not. A method not in [`METHODS`] is left to its own
/// dispatcher, and a call whose params aren't an object has none to check.
pub fn check_known(method: &str, p: &Value) -> Result<(), String> {
    match input_schema(method) {
        Some(schema) => check_names(method, &schema, p),
        None => Ok(()),
    }
}

/// [`check_known`], then that each parameter given has the type the schema publishes: a value of
/// another type was read as if it were absent, and the call ran with the default (#4846).
pub fn check_params(method: &str, p: &Value) -> Result<(), String> {
    let Some(schema) = input_schema(method) else { return Ok(()) };
    check_names(method, &schema, p)?;
    let Some(given) = p.as_object() else { return Ok(()) };
    for (key, value) in given.iter().filter(|(_, v)| !v.is_null()) {
        if let Some(want) = schema["properties"].get(key).and_then(|prop| mistyped(prop, value)) {
            // What someone typed, or marked secret: an error is shown and logged.
            if sim_core::redact::is_content_field(method, key) {
                return Err(format!("`{key}` must be {want}"));
            }
            let quoted = if value.is_number() && want == "a string" { format!(" (write it as \"{value}\")") } else { String::new() };
            return Err(format!("`{key}` must be {want}, not {value}{quoted}"));
        }
    }
    Ok(())
}

/// What `value` should have been, when its type isn't one that `prop` (a parameter's schema) takes.
fn mistyped(prop: &Value, value: &Value) -> Option<String> {
    let types: Vec<&str> = match &prop["type"] {
        Value::String(t) => vec![t],
        Value::Array(list) => list.iter().filter_map(Value::as_str).collect(),
        _ => return None,
    };
    if !types.iter().any(|t| is_a(value, t)) {
        return Some(types.iter().map(|t| type_words(t, prop)).collect::<Vec<_>>().join(" or "));
    }
    let item = prop["items"]["type"].as_str()?;
    value.as_array()?.iter().any(|v| !is_a(v, item)).then(|| type_words("array", prop))
}

fn is_a(v: &Value, ty: &str) -> bool {
    match ty {
        "string" => v.is_string(),
        "number" => v.is_number(),
        "integer" => v.is_i64() || v.is_u64(),
        "boolean" => v.is_boolean(),
        "array" => v.is_array(),
        "object" => v.is_object(),
        _ => true,
    }
}

fn type_words(ty: &str, prop: &Value) -> String {
    let range = match (&prop["minimum"], &prop["maximum"]) {
        (Value::Number(min), Value::Number(max)) => format!(" from {min} to {max}"),
        _ => String::new(),
    };
    match ty {
        "string" => "a string".into(),
        "number" => format!("a number{range}"),
        "integer" => format!("a whole number{range}"),
        "boolean" => "true or false".into(),
        "array" => match prop["items"]["type"].as_str() {
            Some(item) => format!("a list of {item}s"),
            None => "a list".into(),
        },
        _ => "an object".into(),
    }
}

fn check_names(method: &str, schema: &Value, p: &Value) -> Result<(), String> {
    let Some(given) = p.as_object() else { return Ok(()) };
    let known = &schema["properties"];
    let unknown: Vec<&String> = given
        .iter()
        .filter(|(k, v)| !v.is_null() && known.get(k.as_str()).is_none() && !CROSS_CUTTING.contains(&k.as_str()) && !refused_by(method, k))
        .map(|(k, _)| k)
        .collect();
    if unknown.is_empty() {
        return Ok(());
    }
    let names: Vec<String> = known.as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default();
    let said: Vec<String> = unknown
        .iter()
        .map(|k| match closest(k, &names) {
            Some(near) => format!("`{k}` (did you mean `{near}`?)"),
            None => format!("`{k}`"),
        })
        .collect();
    let takes = if names.is_empty() { "takes no parameters".to_owned() } else { format!("takes {}", names.join(", ")) };
    Err(format!("`{method}` has no parameter {}; it {takes}. Nothing was done.", said.join(", ")))
}

fn refused_by(method: &str, key: &str) -> bool {
    OWN_REFUSAL.iter().any(|(m, keys)| *m == method && keys.contains(&key))
}

/// The name in `names` nearest `key`, when it is a few edits away or one contains the other.
fn closest(key: &str, names: &[String]) -> Option<String> {
    let wanted = key.to_ascii_lowercase();
    names
        .iter()
        .map(|n| (edit_distance(&wanted, n), n))
        .filter(|(d, n)| *d <= (wanted.len() / 3).max(1) || (wanted.len() >= 3 && (n.contains(&wanted) || wanted.contains(n.as_str()))))
        .min_by_key(|(d, _)| *d)
        .map(|(_, n)| n.clone())
}

/// The fewest single-character insertions, deletions and substitutions that turn `a` into `b`.
fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = (above + 1).min(row[j] + 1).min(diagonal + usize::from(ca != *cb));
            diagonal = above;
        }
    }
    row[b.len()]
}

fn object(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

/// Methods whose `x`/`y` (and `x1`…`to_y`) are the device's pixels, the space `screen` reports.
/// (`touchpad` takes touchpad units; `xr` turns and moves in radians and meters.)
const IN_PIXELS: &[&str] = &["tap", "swipe", "scroll", "pinch", "multi_touch", "touch", "stylus", "pointer", "vision", "hit_test"];

/// The unit of a parameter, from its name: `_ms`, `_s`, `_pct`, `_kbps`, and pixel coordinates.
fn unit(method: &str, name: &str) -> Option<&'static str> {
    // Said once per point (on its first coordinate), as the description says it for the call: the
    // `tools/list` is in every agent's context (docs/mcp.md "Size budget").
    if IN_PIXELS.contains(&method) && matches!(name, "x" | "x1" | "to_x") {
        return Some("device pixels");
    }
    if method == "scroll" && matches!(name, "dx" | "dy") {
        return Some("device pixels");
    }
    if matches!(method, "pinch" | "multi_touch") && matches!(name, "distance_start" | "distance_end" | "distance" | "finger_spacing") {
        return Some("device pixels");
    }
    if matches!(method, "scene_locate" | "scene_tap") && matches!(name, "x" | "y") {
        return Some("pixels of the scene's slot (scene_render's picture), from its top-left");
    }
    Some(match name {
        _ if name.ends_with("_ms") => "milliseconds",
        _ if name.ends_with("_s") => "seconds",
        "cpu_pct" | "settle_cpu_pct" => "percent of one core",
        _ if name.ends_with("_pct") => "percent",
        _ if name.ends_with("_kbps") => "kilobits per second",
        _ => return None,
    })
}

/// `scene_record`'s `output`: where a take goes and how it is made (`scene_record.rs` checks each
/// value and names what is wrong with it).
fn scene_output() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "path": {"type": "string", "description": "the video file: .mp4 for h264 and hevc_main10, .mov for the ProRes codecs"},
            "frames_dir": {"type": "string", "description": "a directory for a PNG sequence (frame-000001.png, ...)"},
            "fps": {"type": "integer", "minimum": 1, "maximum": 120, "default": 30},
            "width": {"type": "integer", "minimum": 16, "maximum": 4096, "default": 1280},
            "height": {"type": "integer", "minimum": 16, "maximum": 4096, "default": 800},
            "renderer": {"type": "string", "enum": ["auto", "gpu", "software"], "default": "auto"},
            "codec": {
                "type": "string",
                "enum": ["h264", "hevc_main10", "prores_4444", "prores_4444_xq"],
                "default": "h264",
                "description": "what `path` is coded as; a codec this host can't write answers unsupported and says what is missing"
            },
            "bitrate": {"type": "integer", "minimum": 100_000, "maximum": 240_000_000, "description": "average bits per second; not with `crf`"},
            "crf": {"type": "integer", "minimum": 0, "maximum": 51, "description": "a constant quantizer, 0 the best; not with `bitrate`"},
            "supersample": {"type": "integer", "minimum": 1, "maximum": 4, "default": 2, "description": "samples a pixel along each axis, at any size"},
            "png_depth": {"type": "integer", "enum": [8, 16], "default": 8, "description": "bits a `frames_dir` PNG channel has"}
        }
    })
}

/// The schema of one parameter.
fn property(method: &str, param: &Param) -> Value {
    let ty = param.declared.or_else(|| param_type(method, &param.name));
    let mut prop = object(match ty {
        Some(Ty::Str) => json!({"type": "string"}),
        Some(Ty::Num) => json!({"type": "number"}),
        Some(Ty::Int) => json!({"type": "integer"}),
        Some(Ty::Bool) => json!({"type": "boolean"}),
        Some(Ty::StrMap) => json!({"type": "object", "additionalProperties": {"type": "string"}}),
        Some(Ty::IntMap) => json!({"type": "object", "additionalProperties": {"type": "integer"}, "examples": [{"tablet": 1}]}),
        Some(Ty::Obj) if method == "scene_record" && param.name == "output" => scene_output(),
        Some(Ty::Obj) => json!({"type": "object"}),
        Some(Ty::Objects) => json!({"type": "array", "items": {"type": "object"}}),
        Some(Ty::Strings) => json!({"type": "array", "items": {"type": "string"}}),
        Some(Ty::Numbers) => json!({"type": "array", "items": {"type": "number"}}),
        // An intent's flags and user take a name or a number (flags a list of them too): no example
        // (the rule lines below are a budget's).
        Some(Ty::Doc) if param.name == "flags" => json!({"type": ["string", "integer", "array"]}),
        Some(Ty::Doc) if matches!(param.name.as_str(), "user" | "signal" | "android_keycode" | "state") => {
            json!({"type": ["string", "integer"]})
        }
        // What each of these handlers reads (#4846).
        Some(Ty::Doc) if matches!(param.name.as_str(), "text_size" | "api") => json!({"type": ["string", "integer"]}),
        Some(Ty::Doc) if param.name == "task" => json!({"type": ["integer", "string"]}),
        Some(Ty::Doc) if param.name == "dnd" => json!({"type": ["string", "boolean"]}),
        Some(Ty::Doc) if param.name == "frame" => json!({"type": ["string", "object"]}),
        Some(Ty::Doc) if param.name == "bounds" => json!({"type": ["object", "array"]}),
        // `wait_settled` (#4465): a switch, or the wait's settings; `touches` (#6420) likewise.
        Some(Ty::Doc) if matches!(param.name.as_str(), "wait_settled" | "touches") => json!({"type": ["boolean", "object"]}),
        // observe's and watch's display: an id from the frame's displays, `active` or `all` (#4476).
        Some(Ty::Doc) if param.name == "display" => json!({"type": ["integer", "string"], "examples": [0, "active", "all"]}),
        // An example a client can copy: a budget as a list of rule lines.
        Some(Ty::Doc) => json!({"type": ["string", "object", "array"], "examples": [["frames.fps p50 >= 55 error", "cpu.pct mean <= 80"]]}),
        None => json!({}),
    });
    if !param.choices.is_empty() {
        // Choices that mix types (`false`, `"boot"`) say so by leaving the type out.
        let uniform = |f: fn(&Value) -> bool| param.choices.iter().all(f);
        if !(uniform(Value::is_string) || uniform(Value::is_boolean) || uniform(Value::is_number)) {
            prop.remove("type");
        }
        let mut choices = param.choices.clone();
        if param.name == "dnd" {
            // On and off by a switch too (`none` and `off`).
            choices.extend([json!(true), json!(false)]);
        }
        prop.insert("enum".into(), Value::Array(choices));
    }
    if let Some((min, max)) = param.range {
        prop.insert("minimum".into(), min.into());
        prop.insert("maximum".into(), max.into());
    }
    if let Some(default) = &param.default {
        // A default of the parameter's own type; `profile?(slim)` is a string, `first_port?(5554)` a number.
        let fits = match ty {
            Some(Ty::Bool) => default.is_boolean(),
            Some(Ty::Num | Ty::Int) => default.is_number(),
            Some(Ty::Str) => default.is_string(),
            _ => true,
        };
        if fits {
            prop.insert("default".into(), default.clone());
        }
    }
    let mut notes = Vec::new();
    if method == "type" && param.name == "text" {
        // A longer text is refused (#1420); a number in the schema lets a client check first.
        prop.insert("maxLength".into(), sim_core::paste::MAX_TYPE_CHARS.into());
        notes.push(format!("at most {} characters per call", sim_core::paste::MAX_TYPE_CHARS));
    }
    if param.name == "device" {
        notes.push("UDID, name or `booted`".to_owned());
    }
    // tap and swipe (#4470): what an agent passes (an observe frame's `epoch:seq`) and what happens to a stale one.
    if param.name == "frame" && matches!(method, "tap" | "swipe") {
        notes.push("observe's epoch:seq; a stale one is refused".to_owned());
    }
    if let Some(only) = param.only {
        notes.push(format!("{only} only"));
    }
    if let Some(unit) = unit(method, &param.name) {
        notes.push(unit.to_owned());
    }
    if let Some(note) = &param.note {
        notes.push(note.clone());
    }
    if !notes.is_empty() {
        prop.insert("description".into(), notes.join("; ").into());
    }
    Value::Object(prop)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_key_given_as_null_is_not_given() {
        assert!(check_known("widgets", &json!({"device": "d", "nope": null})).is_ok());
        assert!(check_known("widgets", &json!({"device": "d", "nope": "x"})).is_err());
        // `package` is Android's alias of `bundle_id` on every method that takes one.
        assert!(check_known("widgets", &json!({"device": "d", "package": "com.a"})).is_ok());
    }

    use super::*;
    use sim_core::platform::Platform;

    /// Every typed parameter of every method refuses a value of another type, by its name (#4846).
    #[test]
    fn a_value_of_the_wrong_type_is_refused_on_every_method() {
        let mut checked = 0;
        for (method, ..) in METHODS {
            let schema = input_schema(method).expect("a schema");
            for (name, prop) in schema["properties"].as_object().expect("properties") {
                let Some(ty) = prop["type"].as_str() else { continue };
                let wrong = if ty == "string" { json!(26.5) } else { json!("banana") };
                let err = check_params(method, &json!({name.as_str(): wrong})).expect_err("the wrong type");
                assert!(err.starts_with(&format!("`{name}` must be ")), "{method}: {err}");
                assert_eq!(sim_core::error_detail::classify(&err).code, "bad_request", "{method}: {err}");
                checked += 1;
            }
        }
        assert!(checked > 1000, "{checked}");
        let said = |method: &str, p: Value| check_params(method, &p).expect_err("refused");
        assert_eq!(said("create", json!({"runtime": 26.5})), "`runtime` must be a string, not 26.5 (write it as \"26.5\")");
        assert!(said("wait_idle", json!({"timeout_ms": "banana"})).contains("number"));
        assert!(said("exec", json!({"program": "id", "args": [1]})).contains("a list of strings"));
        assert_eq!(check_params("wait_idle", &json!({"timeout_ms": null})), Ok(()));
        assert_eq!(check_params("recording", &json!({"id": "r", crate::UNCOUNTED: true})), Ok(()), "the MCP server's");
        // What was typed or marked secret isn't quoted back.
        assert_eq!(said("type", json!({"text": 4321})), "`text` must be a string");
        for method in ["record_track_append", "recording_track_import"] {
            for rows in [json!("hunter2"), json!([{"kind": "point"}, "hunter2"])] {
                assert_eq!(said(method, json!({"rows": rows})), "`rows` must be a list of objects");
            }
        }
        // Every form a handler reads is let through to it.
        for (method, p) in [
            ("tap", json!({"x": 1, "y": 2, "frame": {"epoch": "e", "seq": 3}})),
            ("swipe", json!({"frame": "e:3"})),
            ("system", json!({"dnd": true})),
            ("system", json!({"dnd": "priority"})),
            ("accessibility", json!({"text_size": 8})),
            ("accessibility", json!({"text_size": "large"})),
            ("window_mode", json!({"bounds": [0, 0, 500, 800], "task": "12"})),
            ("window_mode", json!({"bounds": {"left": 0, "top": 0, "right": 500, "bottom": 800}, "task": 12})),
        ] {
            assert_eq!(check_params(method, &p), Ok(()), "{method} {p}");
        }
        let dnd = &schema("system")["properties"]["dnd"];
        assert!(dnd["enum"].as_array().is_some_and(|e| e.contains(&json!(true)) && e.contains(&json!("priority"))), "{dnd}");
    }

    fn schema(method: &str) -> Value {
        input_schema(method).unwrap_or_else(|| panic!("{method} is a method"))
    }

    #[test]
    fn type_text_says_its_cap() {
        let text = &schema("type")["properties"]["text"];
        assert_eq!(text["maxLength"], 5000);
        assert!(text["description"].as_str().expect("description").contains("5000 characters"));
    }

    #[test]
    fn a_method_that_looks_a_device_up_takes_the_platform_to_look_it_up_in() {
        for method in ["boot", "shutdown", "tap", "info", "launch"] {
            assert_eq!(schema(method)["properties"]["platform"]["enum"], json!(["ios", "android"]), "{method}");
        }
        // `create`'s `device` is a hardware profile, and a method that names no device has no use for it.
        assert!(schema("create")["properties"]["platform"]["enum"].is_array(), "create's own `platform` stays");
        assert!(schema("create")["properties"]["device"].is_object());
        assert!(schema("boot_many")["properties"].get("device").is_none());
        // Where a method lists `platform` itself, its own description and choices are kept.
        assert_eq!(schema("devices")["properties"]["platform"]["enum"], json!(["android", "ios"]));
        // So one that looks a device up and lists `platform` too must give it the choices, or
        // agents lose them (#1573's `device_finish`).
        let unchoiced: Vec<_> = METHODS
            .iter()
            .map(|(method, ..)| *method)
            .filter(|&method| method != "create" && schema(method)["properties"].get("device").is_some())
            .filter(|&method| !schema(method)["properties"]["platform"]["enum"].is_array())
            .collect();
        assert!(unchoiced.is_empty(), "give `platform` its choices, `platform?(ios|android)`: {unchoiced:?}");
    }

    #[test]
    fn android_app_methods_advertise_package_as_bundle_ids_alias() {
        for method in ["launch", "terminate", "uninstall", "mem_meminfo", "hang_watch", "kill", "memory_warning", "privacy"] {
            let s = schema(method);
            assert_eq!(s["properties"]["package"]["type"], "string", "{method}");
            let bundle = s["properties"]["bundle_id"]["description"].as_str().unwrap_or_default();
            assert!(bundle.contains("or `package`"), "{method}: {bundle}");
            assert!(!s["required"].as_array().is_some_and(|r| r.contains(&json!("package"))), "{method}");
        }
        // iOS-only methods keep `bundle_id` alone.
        assert!(schema("mem_history")["properties"].get("package").is_none());
        // `open_url`'s `bundle_id` is both platforms' (#4472): the app that gets the link.
        assert_eq!(schema("open_url")["required"], json!(["device", "url"]));
        assert_eq!(schema("launch")["required"], json!(["device", "bundle_id"]));
    }

    #[test]
    fn required_optional_and_typed() {
        let tap = schema("tap");
        assert_eq!(tap["required"], json!(["device"]), "a point or a selector");
        assert_eq!(tap["properties"]["x"]["type"], "number");
        assert_eq!(tap["properties"]["hold_ms"]["type"], "integer");
        // Android's app-created displays have keys of their own (#4101): the names, but no closed list.
        assert_eq!(tap["properties"]["display"]["type"], "string");
        assert_eq!(tap["properties"]["display"]["description"], "main|outer|inner|carplay|car|<key>");
        assert_eq!(schema("scroll")["properties"]["display"]["enum"][0], "main");
        // A recording's video shows a foldable's two screens alone (#6295).
        assert_eq!(schema("recording_frame")["properties"]["display"]["enum"], json!(["outer", "inner"]));
        assert_eq!(tap["properties"]["device"]["description"], "UDID, name or `booted`");
        assert_eq!(schema("devices").get("required"), None, "every parameter is optional");
        assert_eq!(
            schema("help"),
            json!({"type": "object", "properties": {"method": {"type": "string"}, "full": {"type": "boolean"}, "errors": {"type": "boolean"}}})
        );
        assert_eq!(schema("identity"), json!({"type": "object", "properties": {}}));
    }

    #[test]
    fn platform_sections_are_optional_and_say_where_they_apply() {
        let create = schema("create");
        assert_eq!(create["required"], json!(["name"]));
        assert_eq!(create["properties"]["device_type"]["description"], "iOS only");
        assert!(create["properties"]["system_image"]["description"].as_str().is_some_and(|d| d.starts_with("Android only")));
        // #421: bundles on both platforms; `allow_mismatch` is Android's, a device set iOS's.
        let (export, import) = (schema("export"), schema("import"));
        assert_eq!((&export["required"], &export["properties"]["to"]["type"]), (&json!(["device", "to"]), &json!("string")));
        assert_eq!((&import["required"], &import["properties"]["from"]["type"]), (&json!(["from", "name"]), &json!("string")));
        assert_eq!(import["properties"]["allow_mismatch"]["description"], "Android only");
        assert_eq!((&export["properties"]["set"]["type"], &import["properties"]["set"]["type"]), (&json!("string"), &json!("string")));
        let boot = schema("boot");
        assert_eq!(boot["required"], json!(["device"]));
        assert_eq!(boot["properties"]["env"]["type"], "object");
        assert_eq!(boot["properties"]["settle_foreground"]["default"], true);
        // #223: leaving `profile` out applies none, so the schema names the profiles without defaulting to one.
        let profiles = json!(["slim", "slim-wallpaper", "automobile"]);
        assert_eq!((boot["properties"]["profile"].get("default"), &boot["properties"]["profile"]["enum"]), (None, &profiles));
        assert_eq!(schema("boot_many")["properties"]["profile"]["enum"], profiles);
        // #871: `create` writes one before the first boot, as AutoMobile does; no default either.
        let create = schema("create");
        assert_eq!((create["properties"]["profile"].get("default"), &create["properties"]["profile"]["enum"]), (None, &profiles));
        assert_eq!(create["properties"]["profile"]["description"], "iOS only");
        // `profile` without a `name` reads (#6186); no default.
        // A quoted single value on an optional parameter is its one choice, not a default.
        let quoted = parse_atom("kind?(\"x\")", None).expect("a parameter");
        assert_eq!((quoted.optional, quoted.choices, quoted.default), (true, vec![json!("x")], None));
        let profile = schema("profile");
        assert_eq!(profile["required"], json!(["device"]));
        assert_eq!((profile["properties"]["name"]["enum"].clone(), profile["properties"]["name"].get("default")), (profiles, None));
        assert_eq!(boot["properties"]["audio"]["default"], false);
        assert_eq!(schema("boot_many")["properties"]["first_port"]["default"], 5554);
        assert_eq!(schema("boot_many")["properties"]["devices"], json!({"type": "array", "items": {"type": "string"}}));
    }

    #[test]
    fn admission_is_a_choice_on_every_lifecycle_call() {
        // #275: boot and boot_many may wait; create and clone report or refuse.
        for (method, modes) in [
            ("boot", json!(["ignore", "refuse", "wait"])),
            ("boot_many", json!(["ignore", "refuse", "wait"])),
            ("create", json!(["ignore", "refuse"])),
            ("clone", json!(["ignore", "refuse"])),
            ("session_open", json!(["wait", "refuse"])),
        ] {
            let s = schema(method);
            assert_eq!((&s["properties"]["admission"]["enum"], s["properties"]["admission"].get("default")), (&modes, None), "{method}");
            assert!(!s["required"].as_array().is_some_and(|r| r.contains(&json!("admission"))), "{method}");
        }
        let boot = schema("boot_many");
        assert_eq!(boot["properties"]["admission_timeout_s"], json!({"type": "integer", "description": "seconds"}));
        let check = schema("admission_check");
        assert_eq!(check["required"], json!(["platform"]));
        assert_eq!(check["properties"]["platform"]["enum"], json!(["ios", "android"]));
        assert_eq!(
            (&check["properties"]["form_factor"]["default"], &check["properties"]["count"]["default"]),
            (&json!("phone"), &json!(1))
        );
    }

    #[test]
    fn alternatives_are_all_optional() {
        let write = schema("write");
        assert_eq!(write["required"], json!(["device", "path"]));
        assert!(write["properties"]["text"].is_object() && write["properties"]["base64"].is_object());
        assert_eq!(schema("console")["required"], json!(["device"]));
        assert!(schema("console")["properties"]["commands"].is_object());
        // `audio_route`'s `uid | "default"` is the uid alone, and required: the quoted word is a value, not a name
        // (beside `device`, `platform`, `scope` and the device set).
        assert_eq!(schema("audio_route")["properties"].as_object().map(|p| p.len()), Some(5));
        assert_eq!(schema("audio_route")["required"], json!(["device", "scope", "uid"]));
        let rotary = schema("rotary");
        assert_eq!(rotary["required"], json!(["device"]));
        assert_eq!(rotary["properties"]["delta"]["description"], "Digital Crown units; iOS; give one of `ticks`, `delta`, `press`");
        assert_eq!(one_of("fold"), [["folded", "angle", "posture"]]);
        assert_eq!(one_of("console"), [["command", "commands"]]);
        assert_eq!(one_of("write"), [["text", "base64"]]);
        // `text? | base64?` are both optional, and a lone name or a quoted word is no group.
        assert!(parse("device, text? | base64?").1.is_empty() && one_of("audio_route").is_empty() && one_of("button").is_empty());
        assert_eq!(one_of("tap"), [["x", "selector"]]);
    }

    #[test]
    fn choices_ranges_and_defaults() {
        let button = schema("button");
        let choices = button["properties"]["button"]["enum"].as_array().expect("choices");
        assert!(choices.contains(&json!("home")) && choices.contains(&json!("play-pause")) && choices.contains(&json!("back")));
        assert_eq!(schema("audio_volume")["properties"]["level"], json!({"type": "integer", "minimum": 0, "maximum": 100}));
        assert_eq!(schema("fold")["properties"]["angle"]["maximum"], 180);
        let rotate = schema("rotate");
        assert_eq!(rotate["properties"]["orientation"]["enum"].as_array().map(Vec::len), Some(4));
        assert_eq!(rotate["properties"]["orientation"]["description"], "iOS");
        // Choices of mixed types carry no `type`.
        let inject = &schema("network_shape")["properties"]["inject"];
        assert_eq!(inject["enum"], json!([false, true, "launchd", "boot"]));
        assert_eq!(inject.get("type"), None);
        assert_eq!(schema("network_shape")["properties"]["rules"]["type"], "array");
    }

    #[test]
    fn irregular_grammars_still_list_their_names() {
        let xr = schema("xr");
        assert_eq!(xr["required"], json!(["device", "action"]));
        for name in ["x", "z", "environment", "passthrough", "mode", "phase", "press", "gesture"] {
            assert!(xr["properties"][name].is_object(), "{name}");
        }
        assert_eq!(schema("touchpad")["properties"]["to_x"]["type"], "number");
        // A touch is `x, y`; only a swipe adds `to_x, to_y`.
        assert_eq!(schema("touchpad")["required"], json!(["device", "x", "y"]));
        // `ticks | delta`: an Apple Watch takes either, an Android watch only `ticks`, so neither is
        // required alone; each says it goes with the other.
        assert_eq!(schema("pointer")["required"], json!(["device", "x", "y"]));
        assert_eq!(schema("rotary")["required"], json!(["device"]));
        assert_eq!(one_of("rotary"), [["ticks", "delta", "press"]]);
        assert_eq!(schema("rotary")["properties"]["ticks"]["description"], "give one of `ticks`, `delta`, `press`");
        let stylus = schema("stylus");
        assert_eq!(stylus["required"], json!(["device"]));
        assert_eq!(one_of("stylus"), [["x", "points"]]);
        assert_eq!(
            (stylus["properties"]["button"]["type"].clone(), stylus["properties"]["pressure"]["type"].clone()),
            (json!("boolean"), json!("integer"))
        );
        assert_eq!(schema("button")["properties"]["button"]["type"], "string");
    }

    /// What a dispatcher makes of `p` for the parameters that have defaults: the options it parses
    /// them into, as text. `None`: no reader is known for that method on that platform.
    fn parsed(method: &str, platform: Platform, p: &Value) -> Option<Result<String, String>> {
        fn text<T: std::fmt::Debug>(r: Result<T, String>) -> Option<Result<String, String>> {
            Some(r.map(|v| format!("{v:?}")))
        }
        match (platform, method) {
            (Platform::Android, "boot") => text(crate::android::boot_options(p, false)),
            (Platform::Android, "boot_many") => text(crate::android::boot_many_options_in(p, &emu_avd::STOCK_PORTS, false)),
            (Platform::Android, "import") => text(crate::android::import_allows_mismatch(p)),
            (_, "relocate") => text(Ok(crate::relocate::executes(p))),
            (Platform::Android, "logs") => text(crate::android_logs::options(p)),
            (Platform::Android, "car_start") => text(crate::android_car::start_options(p)),
            (Platform::Android, "shake") => text(crate::android_controls::shake_options(p)),
            (Platform::Android, m) if crate::android_mem::METHODS.contains(&m) => text(crate::android_mem::options(m, p)),
            (Platform::Android, "ui_updates") => text(crate::android_ui_updates::options(p)),
            (Platform::Android, "method_trace") => text(crate::android_method_trace::options(p)),
            (Platform::Android, "profile_vm") => text(crate::android_vm_profile::options(p)),
            (Platform::Android, "touch_latency") => text(crate::touch_latency::Options::parse(p)),
            (_, "build_app") => {
                let mut p = p.clone();
                p["project"] = json!("app.xcodeproj");
                p["scheme"] = json!("App");
                text(crate::build_app::options(&p))
            }
            (_, "host_app_push") => text(crate::host_app_push::dry_run(p)),
            (platform, "host_app_setup") => text(crate::host_app::setup::options(&{
                let mut p = p.clone();
                p["platform"] = json!(platform.as_str());
                p
            })),
            (Platform::Android, "host_app") => text(crate::host_app::options(&{
                let mut p = p.clone();
                p["apk"] = json!("/app.apk");
                p
            })),
            (Platform::Ios, "host_app") => text(crate::host_app_ios::options(&{
                let mut p = p.clone();
                p["app"] = json!("/x.app");
                p
            })),
            (Platform::Android, "android_test") => text(crate::android_test::test_timeout(p)),
            (Platform::Android, "host_test") => text(crate::host_test::options(p)),
            (Platform::Ios, "ui_updates") => text(crate::ui_trace::window(p).and_then(|w| {
                Ok((w, crate::ui_trace::top(p)?, crate::perf::keep_trace(p)?, crate::ui_trace::level(p)?, crate::ui_trace::relaunch(p)?))
            })),
            (_, "hang_watch") => text(crate::ios_hang::action(p)),
            (_, "device_lease") => text(crate::others::wait_options(p)),
            (_, "fold_stress") => text(crate::fold_stress::Request::parse(&{
                let mut p = p.clone();
                (p["bundle_id"], p["seed"]) = (json!("com.example"), json!(1));
                p
            })),
            // Android's `settle` reads what iOS's does.
            (Platform::Android, "settle") => text(crate::settle::options(p)),
            // It needs a platform to read the rest.
            (_, "admission_check") => text(crate::methods::check_params(&{
                let mut p = p.clone();
                p["platform"] = json!("android");
                p
            })),
            (_, "a11y_tree") => text(crate::a11y::options(p)),
            (_, "a11y_element") => text(crate::a11y::check_display(p)),
            (_, "a11y_audit") => text(crate::a11y_audit::options(p)),
            (_, "trace" | "trace_start") => {
                let mut p = p.clone();
                p["duration_s"] = json!(1);
                text(crate::trace::options(method, platform, &p))
            }
            (_, "signposts") => text(crate::signposts::options(p)),
            (_, "contrast_check") => text(crate::contrast::sweep_options(p)),
            (_, "screenshot_compare") => text(crate::compare::shot_options(p)),
            (_, "screen_compare") => text(crate::compare::screen_options(p)),
            (_, "gym_check") => text(crate::gym_check::options(p)),
            (_, "thumbnail") => text(crate::thumbnail::options(p)),
            (_, "reset") => text(crate::device_reset::keep_param(p)),
            (_, "device_snapshot") => text(crate::device_snapshot::params(p)),
            (_, "stream_start") => text(crate::stream::settings(p)),
            (_, "record_start") => text(crate::record::options(p)),
            (_, "recording_hold") => text(crate::record::hold_ttl_s(p)),
            (_, "recording_motion") => text(crate::record::motion_tolerance(p)),
            (_, "frames") => text(crate::frames::window(p)),
            (_, m) if crate::scene_view::METHODS.contains(&m) => text(crate::scene_view::options(p)),
            (_, "plan_runs") => text(crate::plan_runs::parse(p)),
            (_, "record_calls") => text(crate::record_calls::parse(p)),
            (_, "perf_baseline") => text(crate::perf::baseline_options(p)),
            (_, "tooling_inventory") => text(crate::tooling::options(p)),
            (_, "tooling_check") => text(crate::tooling::check::options(p)),
            (_, "tooling_install") => text(crate::tooling::install::options(p)),
            (_, "tooling_stage") => text(crate::tooling::change::stage_options(p)),
            (_, "tooling_apply") => text(crate::tooling::change::apply_options(p)),
            (_, "tooling_cleanup") => text(crate::tooling::cleanup::options(p)),
            (_, "storage") => text(crate::storage::storage_options(p)),
            // It needs a rule to read the rest, and refuses the base's `device` and `settle`, which it doesn't take.
            (_, "reclaim") => text(crate::storage::reclaim_options(&{
                let mut p = p.clone();
                p["broken"] = json!(true);
                if let Some(o) = p.as_object_mut() {
                    o.remove("device");
                    o.remove("settle");
                }
                p
            })),
            (_, "tooling_setup_plan" | "tooling_setup") if crate::tooling::android_setup::is_android(p) => {
                text(crate::tooling::android_setup::options(p))
            }
            (_, "tooling_setup_plan") => text(crate::tooling::setup::options(p)),
            (_, "tooling_setup") => text(crate::tooling::setup::options(p)),
            // It needs the package to read the rest.
            (_, "tooling_rollback") => text(crate::tooling::change::rollback_options(&{
                let mut p = p.clone();
                p["item"] = json!("platform-tools");
                p
            })),
            (_, "network_replay") => text(crate::inspect::replay_options(p)),
            (_, "perf_check") => text(crate::perf::check_options(p)),
            // It needs the app to read the rest, and refuses nothing else the base carries.
            #[cfg(target_os = "macos")]
            (Platform::Ios, "startup_time") => {
                text(crate::startup::options(&with_app(p)).and_then(|(_, kind, runs)| {
                    crate::ios::startup_options(p).map(|(settle, timeout)| (kind.name(), runs, settle, timeout))
                }))
            }
            (_, "startup_time") => {
                text(crate::startup::options(&with_app(p)).and_then(|(_, kind, runs)| {
                    crate::startup::android_setup(p, kind).map(|setup| (kind.name(), runs, format!("{setup:?}")))
                }))
            }
            #[cfg(target_os = "macos")]
            (Platform::Ios, "boot") => text(crate::ios::boot_plan_text(p, false)),
            #[cfg(target_os = "macos")]
            (Platform::Ios, "boot_many") => text(crate::ios::boot_plan_text(p, true)),
            #[cfg(target_os = "macos")]
            (Platform::Ios, "golden_ensure") => text(crate::ios::golden_options_text(p)),
            #[cfg(target_os = "macos")]
            (Platform::Ios, "settle") => text(crate::ios::settle_options(p)),
            (Platform::Android, "park") => text(crate::android_park::park_options(p)),
            (Platform::Android, "unpark") => text(crate::android_park::unpark_options(p)),
            #[cfg(target_os = "macos")]
            (Platform::Ios, "park") => text(crate::ios::park_options(p)),
            #[cfg(target_os = "macos")]
            (Platform::Ios, "unpark") => text(crate::ios::unpark_options(p)),
            #[cfg(target_os = "macos")]
            (Platform::Ios, "logs") => text(crate::ios::log_options(p)),
            (Platform::Android, "wait_idle") => text(crate::idle::android_options(p)),
            (Platform::Ios, "wait_idle") => text(crate::idle::options(crate::idle::QUIET, p)),
            (_, "highlight") => text(crate::highlight::options(p)),
            (_, "screenshot") => text(crate::highlight::wanted(p)),
            (_, "observe" | "watch") => text(crate::observe_shot::wanted(p)),
            (_, "wake_and_unlock") => text(crate::android_wake_unlock::plan(platform, p).map(|plan| plan.timeout)),
            (_, "wait_for") => {
                let mut p = p.clone();
                p.as_object_mut().and_then(|o| o.remove("text"));
                p["for"] = json!("stable");
                text(crate::wait_for::Request::parse(&p))
            }
            (_, "notification") => {
                let mut p = p.clone();
                p["action"] = json!("find");
                p["title"] = json!("Ada");
                for k in ["button", "reply"] {
                    p.as_object_mut().and_then(|o| o.remove(k));
                }
                text(crate::notification::Request::parse(&p))
            }
            (_, "nav_graph" | "explore") => text(crate::navigation::Request::parse(method, p)),
            (_, "navigate_to") => {
                let mut p = p.clone();
                if p.get("via").is_none() && p.get("screen").is_none() {
                    p["screen"] = json!("Home");
                }
                text(crate::navigation::Request::parse(method, &p))
            }
            (_, "share_sheet") => text(crate::share_sheet::Request::parse(p)),
            (Platform::Ios, "crash_reports") => text(crate::ios_failures::reports_request(p)),
            (Platform::Android, "crash_reports") => text(crate::android_crash::request(p)),
            (_, "session_open") => text(crate::session_broker::asked::Asked::read(p)),
            (_, "set_ui_state") => {
                let mut p = p.clone();
                p["fields"] = json!([{"selector": {"text": "Name"}, "value": "Ada"}]);
                text(crate::ui_state::Request::parse(&p))
            }
            (_, "app_state" | "wait_for_app_state" | "background_app" | "crash_app") => {
                let mut p = p.clone();
                p["bundle_id"] = json!("com.example.app");
                if p.get("state").is_none() {
                    p["state"] = json!("running");
                }
                text(crate::app_state::Request::parse(method, &p))
            }
            #[cfg(target_os = "macos")]
            (Platform::Ios, "mem_leaks" | "mem_heap" | "mem_vmmap" | "mem_history") => text(Ok(crate::ios::mem_deadline(p))),
            _ => None,
        }
    }

    /// `p` with the app `startup_time` needs before it reads anything else.
    fn with_app(p: &Value) -> Value {
        let mut p = p.clone();
        p["bundle_id"] = json!("com.example.app");
        p
    }

    /// Parameter names that read as text a person typed or a message's content. A method's
    /// parameter with one of these names is either removed from the audit log, a recording's
    /// export and a plan's record ([`sim_core::redact::content_fields`]) or listed with its reason in
    /// [`sim_core::redact::REVIEWED`], so a new one can't ship unredacted by accident (#4625).
    const TEXTY: &[&str] = &[
        "rows",
        "text",
        "title",
        "body",
        "value",
        "values",
        "message",
        "phrase",
        "content",
        "payload",
        "extras",
        "args",
        "params",
        "command",
        "commands",
        "answer",
        "query",
        "q",
        "note",
        "data",
        "input",
        "sql",
        "expect",
        "edit",
        "ops",
        "usage",
        "android_keycode",
        "pin",
        "password",
        "old",
        "number",
        "url",
        "uri",
        "where",
        "arg",
        "spec",
        "patch",
        "rules",
        "script",
        "predicate",
        "label",
        "base64",
        "plan",
    ];

    /// #5518: a method that takes `secret` has a URL the redactor cuts, and the other way round.
    #[test]
    fn secret_goes_with_a_url_the_redactor_knows() {
        for (method, ..) in METHODS {
            let s = schema(method);
            let field = sim_core::redact::secret_url_field(method);
            assert_eq!(s["properties"].get("secret").is_some(), field.is_some(), "{method}");
            assert!(field.is_none_or(|f| s["properties"].get(f).is_some()), "{method} has no {field:?}");
        }
    }

    #[test]
    fn every_text_like_parameter_is_redacted_or_reviewed() {
        use sim_core::redact::{REVIEWED, is_content_field};
        let mut loose = Vec::new();
        let mut used = std::collections::BTreeSet::new();
        for (method, ..) in METHODS {
            let s = schema(method);
            for name in s["properties"].as_object().expect("properties").keys() {
                if !TEXTY.contains(&name.as_str()) || is_content_field(method, name) {
                    continue;
                }
                match REVIEWED.iter().position(|(m, p, _)| m == method && p == name) {
                    Some(i) => {
                        used.insert(i);
                    }
                    None => loose.push(format!("{method}.{name}")),
                }
            }
        }
        assert!(
            loose.is_empty(),
            "text-like parameters neither redacted nor reviewed: {loose:?}. Add each to `content_fields` in crates/sim-core/src/redact.rs \
             (bump RULES), or to `REVIEWED` there with the reason it stays in the log"
        );
        let stale: Vec<_> =
            REVIEWED.iter().enumerate().filter(|(i, _)| !used.contains(i)).map(|(_, (m, p, _))| format!("{m}.{p}")).collect();
        assert!(stale.is_empty(), "REVIEWED names parameters that are redacted now or no longer exist: {stale:?}");
        for (m, p, why) in REVIEWED {
            assert!(!why.is_empty(), "{m}.{p} needs a reason");
        }
    }

    /// Every `default` a schema advertises is what the server does when the key is left out (#223:
    /// `boot`'s `profile` said "slim" while the server applied none; #221: `contrast_check`'s
    /// `appearance` said "both"). Driven by the table: each method's schema defaults, on each
    /// platform that reads the parameter, through the options its dispatcher parses them into.
    #[test]
    fn every_advertised_default_is_what_the_server_does_without_the_key() {
        let (mut checked, mut unread) = (Vec::new(), Vec::new());
        for (method, ..) in METHODS {
            let s = schema(method);
            for (name, prop) in s["properties"].as_object().expect("properties") {
                let Some(default) = prop.get("default") else { continue };
                // The other parameters a reader needs to reach this one (settle's rule only with settle).
                let mut base = json!({"device": "d", "settle": true});
                let only = prop["description"].as_str().unwrap_or("");
                for &platform in crate::platforms(method) {
                    let reads = match platform {
                        Platform::Ios => !only.contains("Android only"),
                        Platform::Android => !only.contains("iOS only"),
                    };
                    if !reads || (platform == Platform::Ios && !cfg!(target_os = "macos")) {
                        continue;
                    }
                    let Some(omitted) = parsed(method, platform, &base) else {
                        unread.push(format!("{method}.{name} ({platform:?})"));
                        continue;
                    };
                    base[name] = default.clone();
                    let given = parsed(method, platform, &base).expect("the same reader");
                    base.as_object_mut().expect("object").remove(name);
                    assert_eq!(omitted, given, "{method}.{name} on {platform:?}: the schema says {default}, the server does otherwise");
                    assert!(omitted.is_ok(), "{method} on {platform:?}: {omitted:?}");
                    checked.push(format!("{method}.{name}"));
                }
            }
        }
        assert!(unread.is_empty(), "add a reader to `parsed` for these defaults: {unread:?}");
        // Off macOS the iOS readers are skipped, so fewer defaults are reachable.
        assert!(checked.len() >= if cfg!(target_os = "macos") { 8 } else { 4 }, "{checked:?}");
        // The check can fail: a value that isn't the default parses differently.
        let other = |method: &str, p: Value| {
            let base = parsed(method, Platform::Android, &json!({})).expect("reader");
            assert_ne!(base, parsed(method, Platform::Android, &p).expect("reader"), "{method} {p}");
        };
        other("boot", json!({"audio": true}));
        other("contrast_check", json!({"settle_ms": 10}));
        // `profile` has no default: leaving it out applies none.
        let boot = schema("boot");
        assert_eq!(
            (boot["properties"]["profile"].get("default"), &boot["properties"]["profile"]["enum"]),
            (None, &json!(["slim", "slim-wallpaper", "automobile"]))
        );
        #[cfg(target_os = "macos")]
        assert_ne!(
            parsed("boot", Platform::Ios, &json!({})),
            parsed("boot", Platform::Ios, &json!({"profile": "slim"})),
            "boot without a profile applies none"
        );
    }

    #[test]
    fn every_method_has_a_schema_and_every_parameter_a_type() {
        let mut untyped = Vec::new();
        for (method, ..) in METHODS {
            let s = schema(method);
            assert_eq!(s["type"], "object", "{method}");
            for (name, prop) in s["properties"].as_object().expect("properties") {
                // Choices and ranges type themselves; a parameter with neither needs a line in
                // `param_type` so agents see what to send.
                if prop.get("type").is_none()
                    && prop.get("enum").is_none()
                    && !matches!(name.as_str(), "value" | "size" | "option" | "area_id")
                {
                    untyped.push(format!("{method}.{name}"));
                }
            }
        }
        assert!(
            untyped.is_empty(),
            "type these parameters beside the method's row (`name?:int`) or in `param_type` in schema.rs: {untyped:?}"
        );
        assert_eq!(input_schema("nope"), None);
    }

    #[test]
    fn a_type_written_beside_a_parameter_is_its_type_and_beats_the_name_table() {
        let (params, _) = parse("device, brand_new_list?:strings, hold_ms?:int(5), x:str");
        let ty = |n: &str| params.iter().find(|(p, _)| p.name == n).map(|(p, req)| (p.declared, p.optional, *req));
        assert_eq!(ty("brand_new_list"), Some((Some(Ty::Strings), true, false)));
        assert_eq!(ty("hold_ms").map(|t| t.0), Some(Some(Ty::Int)));
        assert_eq!(ty("device"), Some((None, false, true)));
        // `x` is a number by name; the method's own word wins.
        assert_eq!(ty("x"), Some((Some(Ty::Str), false, true)));
        assert_eq!(property("m", &params[1].0)["type"], "array");
        assert_eq!(property("m", &params[3].0)["type"], "string");
        // An unknown word is no type, and the name is still read.
        assert_eq!(parse("a?:wat").0[0].0.declared, None);
    }

    #[test]
    fn an_unknown_parameter_is_refused_with_the_nearest_one() {
        let err = check_known("logs", &json!({"devicee": "booted"})).expect_err("typo");
        assert!(err.contains("`logs` has no parameter `devicee` (did you mean `device`?)"), "{err}");
        assert!(err.ends_with("Nothing was done."), "{err}");
        // No near name: the parameters the method takes are listed.
        let err = check_known("logs", &json!({"zzzzzz": 1})).expect_err("far");
        assert!(err.contains("no parameter `zzzzzz`; it takes ") && !err.contains("did you mean"), "{err}");
        // A method with none says so.
        let err = check_known("identity", &json!({"method": "x"})).expect_err("identity takes none");
        assert!(err.contains("`method`") && err.contains("takes no parameters"), "{err}");
    }

    #[test]
    fn known_cross_cutting_and_unlisted_methods_pass_the_parameter_check() {
        assert_eq!(
            check_known("logs", &json!({"device": "booted", "platform": "ios", "set": "s", "owner": "me", "backend": "native"})),
            Ok(())
        );
        assert_eq!(check_known("logs", &json!({})), Ok(()));
        assert_eq!(check_known("logs", &Value::Null), Ok(()));
        assert_eq!(check_known("not_a_method", &json!({"anything": 1})), Ok(()));
        // A key the dispatcher refuses itself, with a reason, is left to it.
        assert_eq!(check_known("boot", &json!({"device": "x", "park_spare": 1})), Ok(()));
    }
}
