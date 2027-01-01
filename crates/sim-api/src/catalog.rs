//! What each method in [`METHODS`](crate::METHODS) does and where it belongs, beyond its name and
//! parameters: its effect (what a front end's approval prompts read: the MCP server's tool
//! annotations) and its group (the MCP server's toolsets). Every method is classified here on
//! purpose (a test fails for one that isn't), since a client may auto-approve what is read-only.

/// What a method does to a device or the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Changes nothing, on the device or the host.
    Read,
    /// Sets something to a value; repeating it changes nothing more.
    Set,
    /// Does something each time it is called (input, a boot) without destroying anything.
    Act,
    /// May lose data, run code or change what's running; repeating it can differ.
    Danger,
    /// Destroys or overwrites something; repeating it changes nothing more.
    Destroy,
}

impl Effect {
    /// Whether it changes nothing.
    pub fn read_only(self) -> bool {
        self == Effect::Read
    }

    /// Whether it may destroy or overwrite something, or run code that might.
    pub fn destructive(self) -> bool {
        matches!(self, Effect::Danger | Effect::Destroy)
    }

    /// Whether calling it again with the same arguments changes nothing more.
    pub fn idempotent(self) -> bool {
        matches!(self, Effect::Read | Effect::Set | Effect::Destroy)
    }

    /// One sentence for a description an agent reads.
    pub fn sentence(self) -> &'static str {
        match self {
            Effect::Read => "Read-only.",
            Effect::Set => "Sets a value; safe to repeat.",
            Effect::Act => "Acts on the device.",
            Effect::Danger => "Caution: runs code, restarts or replaces state, or writes files; repeating it can differ.",
            Effect::Destroy => "Destructive: deletes or overwrites data; not recovered.",
        }
    }
}

/// The effect of `method`, or `None` for one nobody has classified (a front end then assumes the
/// worst: it writes, and may destroy).
pub fn effect(method: &str) -> Option<Effect> {
    use Effect::*;
    Some(match method {
        "prefs_stores" | "prefs_read" | "prefs_watch" | "sdk_events" => Read,
        // The UI reader (#2121): reads the screen; starting the reader takes the device's one
        // UiAutomation connection, which another client then can't have until it is released.
        "observe" | "watch" => Read,
        // Stops the reader and gives the UiAutomation connection back (#2173): repeating it stops
        // nothing more.
        "observe_stop" => Set,
        // Node and global actions (#2115): input, as `tap` is; the node under a pixel is a read.
        // A notification tapped, answered or dismissed; a find is a read (`call_effect`, #2471).
        "act" | "global_action" | "set_ui_state" | "navigate_to" | "explore" | "notification" | "share_sheet" => Act,
        "nav_graph" => Act,
        "hit_test" | "wait_for" => Read,
        // What is in front (#2447): reads; on iOS the first call starts observe's helper, as observe does.
        "foreground" => Read,
        // The software keyboard (#2436): reads, or with `hide` hides it (`call_effect`: a read
        // without); an editor action is input, as `act` is.
        "keyboard" => Set,
        "ime_action" | "focus_navigate" | "screen_reader_nav" => Act,
        // The system alert (#3433): reads, or with `press` presses one of its buttons (`call_effect`: a read without).
        "system_alert" => Set,
        // The policy applied around actions (#4471): setting it twice is the same.
        "system_alert_policy" => Set,
        // An app's lifecycle (#2442): its state and a wait read; Home with an optional kill, and a crash,
        // change what's running and may lose the app's unsaved state, as `kill` does.
        "app_state" | "wait_for_app_state" => Read,
        "background_app" | "crash_app" => Danger,
        "prefs_write" | "prefs_delete" | "prefs_batch" => Destroy,
        // An app's SQLite databases (#185): listing, the schema and a query read (read-only, a
        // query on `-readonly` and `query_only`); `db_exec` writes the app's live data, as `prefs_write` does.
        "db_list" | "db_tables" | "db_query" => Read,
        "db_exec" => Destroy,
        // A device's trusted CAs (#685): installing one changes what the device trusts, as
        // `network_inspect` does; removing one takes trust away.
        "certs" => Read,
        // The host's inspection CA and the devices given it (#1372): files read, nothing made.
        "inspect_ca" => Read,
        "cert_install" => Danger,
        "cert_remove" => Destroy,
        // Read a corpse of the app: nothing on the device changes.
        // `mem_heap` on Android freezes the app for a moment while ART writes the dump and keeps it as a
        // record of simee's own (the perf store's, retention-capped): it observes the app and changes
        // nothing on the device, as `mem_leaks`' scan, which stops its threads for a moment, doesn't.
        "mem_leaks" | "mem_heap" | "mem_vmmap" | "mem_history" | "mem_meminfo" | "mem_alloc_sites" | "hang_watch" => Read,
        // Observes an app over a window and keeps it as a record of simee's own, as `mem_heap` does.
        // The inspector's agent is a debugger attached to the app for the window (its breakpoints
        // cleared at the end, its file left in the app's code cache for the next one); the trace
        // source is the system's own `perfetto`. On iOS it reads the trace of a library inserted at
        // `launch {ui_trace}`, or records with `xctrace`. None changes what the app or the device does,
        // except `ui_updates {relaunch: true}`, which terminates an untraced app and launches it again
        // (`call_effect`).
        "ui_updates" | "a11y_tree" | "a11y_element" => Read,
        // The same read, and a baseline file of simee's own that only `mode: record` writes (#672).
        "a11y_audit" => Read,
        // An in-device `log stream` read into the server and kept as a record of simee's own, as
        // `frame_stats` reads: nothing on the device changes (#3305).
        "signposts" => Read,
        // ART's method tracing of the app for the window: a profiler on the app, nothing kept on the device.
        "method_trace" => Read,
        // On-demand traces (#668): a recorder on the device or the host, and a record of simee's own.
        // `app_launch` restarts the app (`call_effect`). Stopping one twice changes nothing more.
        "trace_start" | "trace" => Act,
        "trace_stop" => Set,
        "traces" => Read,
        // Samples the vCPUs from the hypervisor: nothing changes in the guest but kptr_restrict,
        // lowered for one kallsyms read and put back; the profile's files go in the AVD's state dir.
        "profile_vm" => Read,
        // Sends touches, and turns the pointer location overlay on for the run and back after (#2521).
        "touch_latency" => Act,
        // A stream sends the screen to a URL (and, with input, takes a viewer's touches); status
        // only renews a lease; stop ends it.
        "stream_start" => Danger,
        "stream_status" | "streams" => Read,
        "stream_stop" => Destroy,
        // A recording writes files under the state directory and encodes the screen (#1040); stopping
        // it twice changes nothing more; `recording` with `keep` sets a flag (`call_effect`).
        "record_start" | "record_mark" | "record_track_append" => Act,
        "record_stop" | "recording_attach" => Set,
        // With `replace` the track that was there is gone for good; without it, it only adds (`call_effect`).
        "recording_track_import" => Destroy,
        // The ring (#1049) holds the screen in memory; arming it twice changes nothing. A save
        // writes a new recording, as a start does.
        "record_ring" => Set,
        "record_save" => Act,
        "record_status" | "recordings" | "recording" | "recording_frame" | "recording_files" => Read,
        // Rows leave redacted; `reveal` raises the call to Danger (`call_effect`, as `network_flows`).
        "recording_events" => Read,
        // Replaces whatever host file is at the caller's path (like `export`); `reveal` writes secrets too (`call_effect`).
        "recording_export" => Danger,
        // Each call without `hold` is another hold; a released one stays released (#6298).
        "recording_hold" => Act,
        "recording_release" => Set,
        "recording_delete" => Destroy,
        // The performance store: reads, opening a record on the host, and deleting. Retention reads
        // with no parameters; with them it prunes at once what the new limits drop (`records_gb: 0`
        // deletes every record), so it is a deletion like `perf_record_delete`.
        "perf_series"
        | "perf_watch"
        | "perf_metrics"
        | "perf_records"
        | "perf_record"
        | "perf_record_query"
        | "perf_record_compare"
        | "mem_artifacts"
        | "mem_artifact" => Read,
        "perf_record_open" => Act,
        "perf_retention" | "perf_record_delete" | "mem_artifact_delete" => Destroy,
        // The farm (#207): its status reads; the ceiling, given one, is set for every process.
        "farm_status" => Read,
        "ready" => Read,
        "farm_ceiling" => Set,
        // The lease table (#2461): taking, renewing, releasing and forcing change who may act; a
        // status reads (`call_effect`).
        "device_lease" => Set,
        // The journal (#2462): listing reads (priors redacted; `reveal` raises it to Danger,
        // `call_effect`); a revert writes back what a lease changed.
        "journal" => Read,
        "journal_revert" => Act,
        // The 3D view of this process (#156): reads, and sets the camera and a device's turn.
        "scene_get" => Read,
        "scene_set" => Set,
        // Like `screenshot`: reads the device and the scene; `scene_render` may write its PNG to `path`.
        "scene_describe" | "scene_render" | "scene_locate" => Read,
        // A tap on the device, where a point of the scene lands.
        "scene_tap" => Act,
        // Plays steps of `scene_set`; one that folds a device folds the guest.
        "scene_play" => Set,
        // Reads the scene and the device, writes the video and frames where `output` says.
        "scene_record" => Act,
        // A check reads the store and keeps a failure as a budget_breach record of simee's own (the
        // store's, retention-capped), as `mem_heap` keeps a dump: it changes nothing else. Recording a
        // baseline overwrites one of the same name.
        "perf_check" | "perf_baselines" => Read,
        // Mock rules (#708): listing reads; setting is under Danger, with `network_shape`.
        "network_mocks" => Read,
        // Breakpoints (#709): listing what is held reads (credentials redacted); setting the rules
        // and releasing a hold (which can edit what the app receives) are under Danger below.
        "network_paused" => Read,
        // The host's SDK, AVD homes and goldens, listed (#859).
        "tooling_inventory" => Read,
        // Reads the manifest cache and fetches manifests older than a day: no archive, no change to the SDK (#860).
        "tooling_check" => Read,
        // The approval policy and pins (#863): each reads with no parameters and sets with them.
        "tooling_policy" | "tooling_pin" => Set,
        // The Android SDK location setting (#3863): a read with no parameters.
        "tooling_sdk" => Set,
        // Downloads into the SDK's download area and unpacks beside the install: nothing in use changes (#862).
        "tooling_stage" | "tooling_install" | "host_app_setup" => Act,
        // `list` reads, `install` downloads, a `remove` run deletes (`call_effect`).
        "tooling_images" => Destroy,
        // They replace installed packages (the old copy is kept for a week, then deleted).
        "tooling_apply" | "tooling_rollback" => Danger,
        // The plan reads; a run deletes (`call_effect`). Its candidates are idle, unreferenced and unpinned.
        "tooling_cleanup" => Destroy,
        // Guided Apple setup (#1357): the plan reads (it saves itself under its token in simee's own
        // state, nothing of the host's); a run installs Homebrew, formulae, an Xcode and
        // runtimes and accepts Apple's license, under the plan's token.
        "tooling_setup_plan" => Read,
        // Disk use (#1495): the listing reads; marks set; a reclaim's plan reads and its run deletes (`call_effect`).
        "storage" => Read,
        "storage_mark" => Set,
        // iOS goldens (#1100): ensure returns the valid one or builds it (and replaces a stale one);
        // asking again changes nothing more.
        "golden_ensure" => Set,
        "golden_list" => Read,
        "reclaim" => Destroy,
        "tooling_setup" => Danger,
        // simee's own Xcode pin (#866): a read with no parameters; setting it changes only simee's and its children's
        // `DEVELOPER_DIR` (`call_effect`: Set). `action: remove` moves an Xcode to the Trash (#3662), so the method is Destroy.
        "tooling_xcode" => Destroy,
        "perf_baseline" => Destroy,
        "help" | "identity" | "host" | "doctor" | "devtools" | "devices_usage" | "memory_sample" | "form_factors" | "devices"
        | "devices_partial" | "runtimes" | "runtimes_partial" | "device_types" | "screen" | "safe_area" | "screenshot" | "thumbnail"
        | "wait_idle" | "frames" | "frame_stats" | "apps" | "ca_debug_state" | "logs" | "app_info" | "tasks" | "users" | "getprop"
        | "processes" | "connections" | "traffic" | "containers" | "ls" | "read" | "du" | "crash_reports" | "failures_watch"
        | "logs_watch" | "stand_ins" | "info" | "defaults_read" | "network_state" | "network_flows" | "network_stats" | "network_env"
        | "audio_state" | "settle" | "admission_check" | "camera_sources" | "camera_links" | "links" | "link_status" => Read,
        // Reads a WAV file on the host; the first call fetches the model into simee's state directory (#2952).
        "audio_transcribe" => Read,
        // Reads APKs on the host, and a device's properties and installed signer when one is named (#5474).
        "apk_check" => Read,
        // Listens to the device's audio tap until it hears what it waits for (#2951).
        "audio_wait" => Read,
        // Reads two images or two saved observe frames on the host, and a device's screen only as a source (#3044).
        // Recording a baseline replaces one (`call_effect`: any other call only reads).
        "screenshot_compare" => Act,
        "screen_compare" => Read,
        // Every check reads through a read method; nothing is written (#2563).
        "gym_check" => Read,
        // Runs any method its plan's steps name; the record methods read or flip a flag (#3339).
        "plan_run" | "plan_suite" => Danger,
        "plan_list" => Read,
        "plan_status" | "plan_runs" => Read,
        "plan_cancel" => Set,
        // Starts or ends a list kept in memory; the device is untouched (#4783).
        "record_calls" => Set,
        // `pools` reads files and the farm; `pool_run` boots, parks and shuts down the pool's members (#3435).
        "pools" => Read,
        // Reads the clip files and `docs/benchmarks.md`; nothing is written or rendered (#3605).
        "demo_list" => Read,
        // Writes the video at `out`; reads the clip and draws on the host's CPU (#3605).
        "demo_render" => Act,
        // Runs the code in the files it is given, on the host (host ART) or through Gradle (#4486).
        "host_app" | "host_test" | "android_test" => Danger,
        // The apps it keeps: a list in memory, and the end of one's processes (#5838).
        "host_app_runs" => Read,
        "host_app_stop" => Destroy,
        // Runs the build code of the project it is given, on the host (#4784).
        "build_app" => Danger,
        "pool_run" => Act,
        // `pool_set` writes the pool's file, replacing the one there; `pool_drain` lets its members go, deleting the devices it made; `pool_delete` does and removes its files (#2466).
        "pool_set" => Set,
        "pool_drain" | "pool_delete" => Destroy,
        // `sessions` reads the store; opening takes a lease and may boot, closing resets the device (#3434), a heartbeat keeps it held (#5119).
        "sessions" | "session_status" | "session_watch" | "device_incidents" | "requirement_resolve" => Read,
        "session_open" | "session_close" | "session_heartbeat" | "session_token" => Act,
        // A request can run a trigger or reset the app's keystore; the capabilities are a read (#3338).
        "sdk_request" => Danger,
        "sdk_capabilities" => Read,
        // Replaces whatever host file is at the caller's path (like `export`); with bodies or reveal
        // it writes secrets too (`call_effect`).
        "network_har" => Danger,
        // A device parked (or unparked) again changes nothing more (#653).
        "park" | "unpark" => Set,
        // Saved with the device and applied live: linking the same source again changes nothing.
        "camera_link" | "camera_unlink" => Set,
        // Linking the same devices again returns the link they make. CoreSimulator's unpair may shut
        // the watch down and erase it (docs/design/device-links.md, open question 12).
        "link" => Set,
        "unlink" => Destroy,
        "appearance"
        | "location"
        | "status_bar"
        | "clear_status_bar"
        | "content_size"
        | "increase_contrast"
        | "accessibility"
        | "accessibility_reset"
        | "dynamic_island"
        | "backlight"
        | "keyboard_language"
        | "hardware_keyboard"
        | "keyboard_layout"
        | "ca_debug"
        | "network_clear"
        | "audio_volume"
        | "audio_route"
        | "audio_mute"
        | "mic_source"
        | "fold"
        | "environment"
        | "device_finish"
        | "highlight"
        | "carplay"
        | "profile"
        | "privacy"
        | "car_stop" => Set,
        // The console's battery, radio and sensors (#160): each reads back what it set.
        "battery" | "cellular" | "sensor" | "port_reverse" => Set,
        // Fault injection (#165): kills apps and fills /data; repeating a trim or kill can differ.
        // `manufacturer_profile` runs a kill profile (#2484), as `fault` does.
        "fault" | "integrity" | "manufacturer_profile" => Danger,
        "fault_state" => Read,
        // Overrides an app's compat changes (and stops it); `action: list` only reads.
        "app_compat" => Set,
        // App ops and the notification policy (#2472): each reads back what it set; get reads
        // (`call_effect`), and setting the same value again changes nothing more.
        "app_ops" | "notification_policy" => Set,
        // Android notifications (#2471): `notifications` only reads; a post adds one.
        "notifications" | "notifications_watch" | "push_readiness" => Read,
        "notification_post" => Act,
        // Android's display density and size (#159): reads back what it set; reset puts both back.
        "display_density" => Set,
        // The settings provider (#2444): get and list read (`call_effect`); put and delete read back
        // what they did, and repeating either changes nothing more.
        "settings" => Set,
        // Moves a task to a windowing mode and reads the dump back (#2483); asking for the mode it is in changes nothing.
        "window_mode" => Set,
        // Ambient on or off and a surface put on the watch (#2523); repeating either changes nothing more.
        "wear" => Set,
        // Android's connectivity toggles (#2445): reads back what it set; setting the same value again changes nothing more.
        "connectivity" => Set,
        // The cutout and navigation overlays, force dark (#2484): reads back what it set; repeating it changes nothing more.
        "display_profile" => Set,
        // The screen lock credential (#2473): sets or clears it; a PIN is secret and never read back.
        "screen_lock" => Set,
        // One system property (#4779): read back, and setting it again changes nothing more.
        "setprop" => Set,
        // Starts or ends a recording of the vibrations apps ask for (#2954): only the mark on the host changes; read only reads.
        "haptics" => Set,
        // Starts, changes or stops a simulated BLE peripheral (#2524); `call_effect` lowers its status.
        "ble_peripheral" => Act,
        // Deletes an app's keys (#2517), and what they encrypted with them; `call_effect` lowers its reads.
        "keystore" => Destroy,
        // Deletes an app's keychain items (#2518); `call_effect` lowers its list.
        "keychain_items" => Destroy,
        // Shows, patches or dismisses a prototype on the device (#3330); `call_effect` lowers its reads.
        "prototype" => Act,
        // Writes a file only at `path`; changes nothing on a device (#2533).
        "prototype_export" => Act,
        // Runs a spec in this process and keeps nothing (#4061).
        "prototype_run" => Read,
        // Writes an APK at `path`, and once a key in simee's state; changes nothing on a device (#4050).
        "prototype_stamp" => Act,
        "keyboard_profiles" => Set,
        // Wakes and unlocks the device (#2450): a device already awake and unlocked is left alone.
        "wake_and_unlock" => Set,
        // Copies a file over the one at the destination (#2475): the device's for push_file, the host's for pull_file.
        "push_file" | "pull_file" => Destroy,
        // Device-wide state (#2446): each setting is read back, and setting it again changes nothing more.
        "system" | "clock" => Set,
        // Keep the screen on (#2463): each setting is read back, and repeating it changes nothing more.
        "screen_awake" => Set,
        // Reads what each group left (#2519); setting it again changes nothing more.
        "device_resources" => Set,
        // A provider's rows (#2476): a query reads; the rest change a provider's data or run its code.
        "content" => Act,
        "seed" => Act,
        // Input methods (#2438): each change is read back, and repeating it changes nothing more.
        "ime" => Set,
        // A bind adds an id each time; a remove deletes one.
        "widgets" => Act,
        // App links (#2440): get reads; set, verify and reset change what the system routes to the app.
        "app_links" => Set,
        // Scheduled work (#2513): `jobs` lists, or with `run` starts one job now (`call_effect` reads the list); `alarms` lists.
        "jobs" | "media_session" => Act,
        "alarms" => Read,
        // The clipboard (#162): reading changes nothing; setting the same text again changes nothing more.
        "clipboard_get" => Read,
        "clipboard_set" => Set,
        // Language, locale, time zone and right-to-left (#164): an Android language or locale change
        // can `am restart` the framework, which stops every app, as `terminate` stops one.
        "locale" => Danger,
        // Photos and videos into the library (#163): each call adds copies (Android names them
        // apart, never replacing a file), so a repeat adds more.
        "add_media" => Act,
        // Documents into shared storage or On My iPhone (#3047): like add_media, a repeat adds
        // more copies under new names and replaces nothing.
        "add_files" => Act,
        // Reads; with a target, sizes the balloon and reads back what it holds.
        "memory" => Set,
        // A call rings and an SMS is stored each time; a shake swings the accelerometer and puts it back.
        "phone_call" | "sms" | "shake" => Act,
        // Siri opens and acts on the request each time (#2486): a repeat asks again.
        "siri" => Act,
        // CtrlProxy's runner (#2458): installs apps and runs an XCUITest that drives the device.
        "ctrlproxy" => Danger,
        // Takes audio focus from the app that holds it, or gives it back (#2953): the app reacts each time.
        "audio_event" => Act,
        // A route moves the location over time; a motion trace reads the sensors or plays them and puts them back (#191).
        "location_route" | "motion_trace" => Act,
        "create" | "boot" | "boot_many" | "clone" | "rename" | "tap" | "swipe" | "scroll" | "touch" | "button" | "type" | "key"
        | "open_url" | "install" | "host_app_push" | "memory_warning" | "biometric" | "rotate" | "rotary" | "watch_gesture"
        | "remote_swipe" | "xr" | "touchpad" | "select" | "stylus" | "pointer" | "vision" | "vehicle" | "audio_capture_stop"
        | "audio_synthesize" | "contrast_check" | "import" | "car_start" | "car_prepare" => Act,
        // Several fingers at once, a drag along a path, and a drag and drop (#1176).
        "pinch" | "multi_touch" | "drag_path" | "drag_and_drop" => Act,
        // Restarts backboardd and SpringBoard (#1177): the app in front goes to the background, as with home.
        "repair_input" => Act,
        // Runs programs, starts apps with an environment, replaces a network profile (inject "boot"
        // reboots the device), delivers a payload, writes a recording or a bundle to a path, drives
        // the console, signals a process. `notify` is here for Android, where it is an `am broadcast`
        // with arbitrary typed extras, sent as the shell user (who holds many development
        // permissions) to any exported receiver of any app: closer to `push` than to a tap.
        // `network_inspect` changes what the device trusts (a root CA) and reads its HTTPS;
        // `network_replay` sends a captured request again, with the device's credentials, to a
        // server that may act on it (a POST twice). `network_mock` changes what apps receive
        // (answers, delays, rewrites), as `network_shape` does what they can reach.
        "exec"
        | "launch"
        | "prototype_launch"
        | "startup_time"
        | "push"
        | "notify"
        | "intent"
        | "network_shape"
        | "network_mock"
        | "network_breakpoints"
        | "network_release"
        | "network_inspect"
        | "network_replay"
        | "console"
        | "audio_capture_start"
        | "kill"
        | "app_export"
        | "export" => Danger,
        // The old directory goes once the copy is checked. Without `dry_run: false` it plans (`call_effect`).
        "relocate" => Destroy,
        "delete" | "erase" | "shutdown" | "shutdown_all" | "rm" | "uninstall" | "terminate" | "reset_keychain" | "clear_container"
        | "write" | "defaults_write" | "app_import" => Destroy,
        // A device back at its baseline (#2464): uninstalls apps and clears their data; `status` only reads.
        "reset" | "device_snapshot" => Destroy,
        _ => return None,
    })
}

/// The effect of one call, which its arguments can move from its method's [`effect`]. Raised: a
/// `network_flows` with `reveal: true` returns decrypted bodies and credential headers as sent
/// (bearer tokens, cookies), and a `network_har` with `bodies` or `reveal` writes them to a file
/// ([`crate::reveals_secrets`]), so each is `Danger`; a read-only client can't make it and any
/// other confirms it. Lowered: a `farm_ceiling` with no limit given only reads.
pub fn call_effect(method: &str, params: &serde_json::Value) -> Option<Effect> {
    if crate::inspect::reveals_secrets(method, params) {
        return Some(Effect::Danger);
    }
    if method == "farm_ceiling" && !sets_farm_limits(params) {
        return Some(Effect::Read);
    }
    if method == "screenshot_compare" && !crate::compare::baseline::records(params) {
        return Some(Effect::Read);
    }
    // With no shapes and no `clear`, `highlight` only reads what shows.
    if method == "highlight"
        && params.get("shapes").is_none_or(serde_json::Value::is_null)
        && params.get("clear").and_then(serde_json::Value::as_bool) != Some(true)
    {
        return Some(Effect::Read);
    }
    // A lease's status changes nothing: only it reads.
    if method == "device_lease" && params.get("action").and_then(serde_json::Value::as_str).is_none_or(|a| a == "status") {
        return Some(Effect::Read);
    }
    // `biometric {action: status}` only reads what is enrolled.
    if method == "biometric" && params.get("action").and_then(serde_json::Value::as_str) == Some("status") {
        return Some(Effect::Read);
    }
    // Asked for no change, `integrity` only reads.
    if method == "integrity" && ["preset", "signals", "reset"].iter().all(|k| params.get(k).is_none_or(serde_json::Value::is_null)) {
        return Some(Effect::Read);
    }
    // A graph is read unless the call learns or forgets one.
    if method == "nav_graph" && params.get("action").and_then(serde_json::Value::as_str).is_none_or(|a| a == "read") {
        return Some(Effect::Read);
    }
    // `haptics {action: read}` only reads the vibrations recorded so far.
    if method == "haptics" && params.get("action").and_then(serde_json::Value::as_str) == Some("read") {
        return Some(Effect::Read);
    }
    // `ble_peripheral {action: status}` only reads.
    if method == "ble_peripheral" && params.get("action").and_then(serde_json::Value::as_str) == Some("status") {
        return Some(Effect::Read);
    }
    // `keystore`'s list and attestation leave the app's keys alone.
    if method == "keystore" && matches!(params.get("action").and_then(serde_json::Value::as_str), Some("list" | "attestation")) {
        return Some(Effect::Read);
    }
    // `keychain_items` lists unless it is told to delete.
    if method == "keychain_items" && params.get("action").and_then(serde_json::Value::as_str).unwrap_or("list") == "list" {
        return Some(Effect::Read);
    }
    // An import adds a track, and the same one again changes nothing; only `replace` overwrites one.
    if method == "recording_track_import" && params.get("replace").and_then(serde_json::Value::as_bool) != Some(true) {
        return Some(Effect::Set);
    }
    // `prototype`'s status, inspect and await_event only read.
    if method == "prototype"
        && matches!(params.get("action").and_then(serde_json::Value::as_str), Some("status" | "inspect" | "await_event" | "list_saved"))
    {
        return Some(Effect::Read);
    }
    // `prototype_export` of a shown prototype (`id`) reads the server's own record; with `path` it writes a file.
    if method == "prototype_export"
        && params.get("id").is_some_and(serde_json::Value::is_string)
        && ["spec", "assets", "path"].iter().all(|k| params.get(k).is_none_or(serde_json::Value::is_null))
    {
        return Some(Effect::Read);
    }
    if method == "manufacturer_profile" && matches!(params.get("action").and_then(serde_json::Value::as_str), Some("list" | "describe")) {
        return Some(Effect::Read);
    }
    if method == "keyboard_profiles" && params.get("set").is_none_or(serde_json::Value::is_null) {
        return Some(Effect::Read);
    }
    // Allowed to, `install` uninstalls the app that is there, with its data (#4780).
    if method == "install" && params.get("allow_destructive_recovery").and_then(serde_json::Value::as_bool) == Some(true) {
        return Some(Effect::Destroy);
    }
    // An installed app's data cleared by its id is `clear_container`'s effect (#5513).
    if method == "install"
        && params.get("existing").is_some_and(|v| !v.is_null())
        && params.get("reset_data").and_then(serde_json::Value::as_bool) == Some(true)
    {
        return Some(Effect::Destroy);
    }
    // `privacy {action: read}` only reads the app's permission states.
    if method == "privacy" && params.get("action").and_then(serde_json::Value::as_str) == Some("read") {
        return Some(Effect::Read);
    }
    // With nothing to change, the tooling policy and pins only read.
    if method == "tooling_policy" && !crate::tooling::policy_sets(params) {
        return Some(Effect::Read);
    }
    if method == "tooling_pin" && !crate::tooling::pin_sets(params) {
        return Some(Effect::Read);
    }
    if method == "tooling_sdk" && !crate::tooling::sdk::sets(params) {
        return Some(Effect::Read);
    }
    if method == "tooling_xcode" {
        if !crate::tooling::xcode_sets(params) {
            return Some(Effect::Read);
        }
        // An install adds an app and replaces none.
        if params.get("action").and_then(serde_json::Value::as_str) == Some("install") {
            return Some(Effect::Act);
        }
        // Pinning and unpinning (no `action`) is simee's own state; a remove keeps the method's Destroy.
        if params.get("action").is_none_or(serde_json::Value::is_null) {
            return Some(Effect::Set);
        }
    }
    // `recording` reads a manifest; with `keep` it pins or unpins the recording, with `label` it names it.
    if method == "recording" && ["keep", "label"].iter().any(|k| params.get(k).is_some_and(|v| !v.is_null())) {
        return Some(Effect::Set);
    }
    // `logs` reads; `stop_stream: true` stops the device's kept stream, which other clients and
    // watches use, and drops its kept history.
    if method == "logs" && params.get("stop_stream").and_then(serde_json::Value::as_bool).unwrap_or(false) {
        return Some(Effect::Set);
    }
    // `clear: true` empties an Android device's log buffers (#2477): what was in them is gone.
    if method == "logs" && params.get("clear").and_then(serde_json::Value::as_bool).unwrap_or(false) {
        return Some(Effect::Destroy);
    }
    // `watch` reads; `stop: true` ends the device's feed, which every caller in the process shares
    // (their next poll starts a new one and is reset), as `logs {stop_stream: true}` does.
    if method == "watch" && params.get("stop").and_then(serde_json::Value::as_bool).unwrap_or(false) {
        return Some(Effect::Set);
    }
    // `observe` and `watch` read; `automation: "assert"` turns the device's automation mode on and
    // holds it until `observe_stop` (iOS, #2180). iOS's default asserts too (#2228), but gives way
    // to another assert and is put back when the reader stops: a read, which Android's is.
    if matches!(method, "observe" | "watch") && params.get("automation").and_then(serde_json::Value::as_str) == Some("assert") {
        return Some(Effect::Set);
    }
    // `jobs` runs a job only with `run` or `run_worker`; `workers` has the app run a diagnostics worker (#2513).
    if method == "jobs"
        && ["run", "run_worker"].iter().all(|k| params.get(k).is_none_or(serde_json::Value::is_null))
        && params.get("workers").and_then(serde_json::Value::as_bool) != Some(true)
    {
        return Some(Effect::Read);
    }
    // `media_session` reads unless it sends a key (#2520).
    if method == "media_session" && matches!(params.get("action").and_then(serde_json::Value::as_str), None | Some("get")) {
        return Some(Effect::Read);
    }
    // `jobs` runs a job only with `run` (#2513).
    if method == "jobs" && params.get("run").is_none_or(serde_json::Value::is_null) {
        return Some(Effect::Read);
    }
    // `wear` lists with `action: list` (#2523), unless it sets ambient too.
    if method == "wear"
        && params.get("action").and_then(serde_json::Value::as_str) == Some("list")
        && params.get("ambient").is_none_or(serde_json::Value::is_null)
    {
        return Some(Effect::Read);
    }
    // `keyboard` hides the keyboard only with `hide: true` (#2436).
    if method == "keyboard" && params.get("hide").and_then(serde_json::Value::as_bool) != Some(true) {
        return Some(Effect::Read);
    }
    // `system_alert` presses a button only with `press` (#3433).
    if method == "system_alert" && params.get("press").is_none_or(serde_json::Value::is_null) {
        return Some(Effect::Read);
    }
    // `notification` only looks with find and wait (#2471, #5630).
    if method == "notification" && matches!(params.get("action").and_then(serde_json::Value::as_str), Some("find" | "wait")) {
        return Some(Effect::Read);
    }
    // `settings` changes the device only with put and delete (#2444).
    if method == "settings" && matches!(params.get("action").and_then(serde_json::Value::as_str), Some("get" | "list")) {
        return Some(Effect::Read);
    }
    // `reset` changes nothing with `status`, which is also what it does with no `action` (#2464, #4207).
    if method == "reset" && params.get("action").and_then(serde_json::Value::as_str).is_none_or(|a| a == "status") {
        return Some(Effect::Read);
    }
    // `device_snapshot` lists by default; a capture changes no state of the device's, but stops its apps (#2511).
    if method == "device_snapshot" {
        match params.get("action").and_then(serde_json::Value::as_str) {
            None | Some("list") => return Some(Effect::Read),
            _ => {}
        }
    }
    // `appearance` with neither a `mode` nor `follow_host` reads the mode in force (#4207).
    if method == "appearance"
        && params.get("mode").is_none_or(serde_json::Value::is_null)
        && params.get("follow_host").and_then(serde_json::Value::as_bool) != Some(true)
    {
        return Some(Effect::Read);
    }
    // `content` query only reads (#2476).
    if method == "content" && params.get("action").and_then(serde_json::Value::as_str) == Some("query") {
        return Some(Effect::Read);
    }
    // `system` and `clock` only read when no field or time is given (#2446).
    let given = |k: &str| params.get(k).is_some_and(|v| !v.is_null());
    if method == "system" && !["dnd", "animation_scale", "brightness", "screen_timeout_ms"].iter().any(|k| given(k)) {
        return Some(Effect::Read);
    }
    // `profile` without a `name` lists the ones applied (#6186); an `undo` without one is refused.
    if method == "profile" && !given("name") {
        return Some(Effect::Read);
    }
    // `screen_awake` without `on` reads (#2463).
    if method == "device_resources" && !given("resources") && params.get("restore").and_then(serde_json::Value::as_bool) != Some(true) {
        return Some(Effect::Read);
    }
    if method == "screen_awake" && !given("on") {
        return Some(Effect::Read);
    }
    // `content_size` without `size` reads the size in force.
    if method == "content_size" && !given("size") {
        return Some(Effect::Read);
    }
    if method == "clock" && !given("time_s") && !given("offset_s") && params.get("host") != Some(&serde_json::Value::Bool(true)) {
        return Some(Effect::Read);
    }
    // `widgets` list and read only read (#3050).
    if method == "widgets" && matches!(params.get("action").and_then(serde_json::Value::as_str), None | Some("list" | "read")) {
        return Some(Effect::Read);
    }
    // `ime` list and current only read (#2438).
    if method == "ime" && matches!(params.get("action").and_then(serde_json::Value::as_str), None | Some("list" | "current")) {
        return Some(Effect::Read);
    }
    // A relative move lands somewhere else each time it is called.
    if method == "clock" && given("offset_s") {
        return Some(Effect::Act);
    }
    // `app_ops` reads unless it is given a mode; `notification_policy` unless it is given something to set (#2472).
    if method == "app_ops" && !given("mode") {
        return Some(Effect::Read);
    }
    if method == "notification_policy" && !["enabled", "dnd_access", "listener_access"].iter().any(|k| given(k)) {
        return Some(Effect::Read);
    }
    // `app_compat` changes an app's overrides with enable, disable and reset; list only reads.
    if method == "app_compat" && params.get("action").and_then(serde_json::Value::as_str) == Some("list") {
        return Some(Effect::Read);
    }
    // A cleanup is a dry run unless it says otherwise: it plans and reads.
    if method == "tooling_cleanup" && !crate::tooling::cleanup::executes(params) {
        return Some(Effect::Read);
    }
    if method == "tooling_images" {
        let action = params.get("action").and_then(serde_json::Value::as_str);
        if !crate::tooling::images::changes(params) {
            return Some(Effect::Read);
        }
        if action == Some("install") {
            return Some(Effect::Act);
        }
    }
    if method == "relocate" && !crate::relocate::executes(params) {
        return Some(Effect::Read);
    }
    if method == "reclaim" && !crate::storage::executes(params) {
        return Some(Effect::Read);
    }
    // `ui_updates {relaunch: true}` terminates an app that wasn't launched with the tracer and
    // launches it again (#738): `launch`'s class, Danger (it restarts what's running and resets the
    // app's state). Not `terminate`'s Destroy: the app is running again afterwards, nothing is
    // left deleted or stopped, and a second call differs from the first (it finds the app traced).
    if method == "ui_updates" && params.get("relaunch").and_then(serde_json::Value::as_bool).unwrap_or(false) {
        return Some(Effect::Danger);
    }
    // The `app_launch` template launches the app, ending a running instance: `launch`'s class (#668).
    if matches!(method, "trace_start" | "trace") && params.get("template").is_some_and(|t| t == "app_launch") {
        return Some(Effect::Danger);
    }
    effect(method)
}

/// Whether `method` reaches beyond the device and the host: `open_url` hands a URL to the device,
/// which may fetch it from anywhere, `stream_start` sends the screen to a media server that
/// relays it to any viewer, `tooling_check` fetches Google's SDK manifests and `tooling_stage` its
/// archives, `tooling_setup_plan` the list of Xcode releases, and `tooling_setup` and `tooling_xcode` get an Xcode from Apple
/// through the browser, or `tooling_xcode` one from an address or a bucket, and setup its runtimes. Everything
/// else stays on this machine.
pub fn open_world(method: &str) -> bool {
    matches!(
        method,
        "open_url"
            | "stream_start"
            | "tooling_check"
            | "tooling_stage"
            | "tooling_install"
            | "host_app_setup"
            | "tooling_images"
            | "tooling_apply"
            | "tooling_setup"
            | "tooling_setup_plan"
            | "tooling_xcode"
    )
}

/// What a method is for: the MCP server's toolsets, which a client picks from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    /// Listing, creating, booting and destroying devices.
    Lifecycle,
    /// Installing, launching and stopping apps, and what they may do.
    Apps,
    /// Touches, buttons, keys, gestures and the hardware a form factor has.
    Input,
    /// The screen, contrast and logs.
    Observe,
    /// The device's settings and simulated conditions.
    Settings,
    /// Processes, sockets, memory, render overlays, programs, the console.
    Debug,
    /// The device's files and preference domains.
    Files,
    /// An app's typed preference stores.
    Prefs,
    /// Network shaping.
    Network,
    /// The device's audio on the host.
    Audio,
    /// The screen streamed over WebRTC (WHIP).
    Stream,
    /// The device's cameras and the host's camera sources.
    Camera,
    /// The host and the server itself.
    Host,
    /// Performance history: series, records and their retention.
    Perf,
    /// Recording a device: takes, markers and the recordings on disk.
    Record,
}

impl Group {
    pub const ALL: [Group; 15] = [
        Group::Lifecycle,
        Group::Apps,
        Group::Input,
        Group::Observe,
        Group::Settings,
        Group::Debug,
        Group::Files,
        Group::Prefs,
        Group::Network,
        Group::Audio,
        Group::Stream,
        Group::Camera,
        Group::Host,
        Group::Perf,
        Group::Record,
    ];

    /// The name a client picks it by.
    pub fn name(self) -> &'static str {
        match self {
            Group::Lifecycle => "lifecycle",
            Group::Apps => "apps",
            Group::Input => "input",
            Group::Observe => "observe",
            Group::Settings => "settings",
            Group::Debug => "debug",
            Group::Files => "files",
            Group::Prefs => "prefs",
            Group::Network => "network",
            Group::Audio => "audio",
            Group::Stream => "stream",
            Group::Camera => "camera",
            Group::Host => "host",
            Group::Perf => "perf",
            Group::Record => "record",
        }
    }

    pub fn from_name(name: &str) -> Option<Group> {
        Group::ALL.into_iter().find(|g| g.name() == name)
    }
}

/// The group of `method`, or `None` for one nobody has placed.
pub fn group(method: &str) -> Option<Group> {
    use Group::*;
    Some(match method {
        "help" | "identity" | "host" | "doctor" | "devtools" | "devices_usage" | "memory_sample" | "farm_status" | "ready"
        | "farm_ceiling" | "scene_get" | "scene_set" | "scene_describe" | "scene_render" | "scene_locate" | "scene_tap" | "scene_play"
        | "scene_record" | "tooling_inventory" | "tooling_check" | "tooling_policy" | "tooling_pin" | "tooling_stage"
        | "tooling_install" | "tooling_apply" | "tooling_rollback" | "tooling_cleanup" | "tooling_setup_plan" | "tooling_setup"
        | "tooling_xcode" | "tooling_sdk" | "tooling_images" | "storage" | "reclaim" | "storage_mark" => Host,
        "form_factors" | "devices" | "devices_partial" | "runtimes" | "runtimes_partial" | "device_types" | "create" | "delete"
        | "boot" | "boot_many" | "admission_check" | "settle" | "profile" | "clone" | "rename" | "relocate" | "export" | "import"
        | "shutdown" | "shutdown_all" | "erase" | "reset" | "device_snapshot" | "info" | "park" | "unpark" | "device_lease" | "journal"
        | "journal_revert" => Lifecycle,
        "golden_ensure" | "golden_list" => Lifecycle,
        // Pairing is creating and booting devices together (docs/design/device-links.md).
        "link" | "unlink" | "links" | "link_status" => Lifecycle,
        "screen" | "safe_area" | "screenshot" | "thumbnail" | "wait_idle" | "frames" | "frame_stats" | "signposts" | "contrast_check"
        | "logs" | "logs_watch" | "ui_updates" | "a11y_tree" | "a11y_element" | "a11y_audit" | "method_trace" | "observe" | "watch"
        | "observe_stop" | "profile_vm" | "sdk_events" | "hit_test" | "wait_for" | "foreground" | "highlight" | "screenshot_compare"
        | "screen_compare" | "gym_check" => Observe,
        "plan_run"
        | "plan_suite"
        | "plan_list"
        | "plan_status"
        | "plan_runs"
        | "plan_cancel"
        | "record_calls"
        | "pools"
        | "demo_list"
        | "demo_render"
        | "host_app"
        | "host_app_runs"
        | "host_app_stop"
        | "host_app_setup"
        | "host_app_push"
        | "host_test"
        | "android_test"
        | "build_app"
        | "pool_run"
        | "pool_set"
        | "pool_drain"
        | "pool_delete"
        | "requirement_resolve"
        | "session_open"
        | "session_close"
        | "session_heartbeat"
        | "session_token"
        | "session_status"
        | "session_watch"
        | "sessions"
        | "device_incidents"
        | "system_alert_policy" => Host,
        "sdk_request" | "sdk_capabilities" => Debug,
        "tap" | "swipe" | "scroll" | "touch" | "button" | "type" | "key" | "select" | "rotate" | "fold" | "xr" | "touchpad" | "stylus"
        | "rotary" | "watch_gesture" | "remote_swipe" | "pointer" | "vision" | "biometric" | "sensor" | "shake" | "motion_trace"
        | "repair_input" | "siri" => Input,
        // Wake and unlock (#2450): the wake key or Home, then a dismissal and the PIN.
        "wake_and_unlock" => Input,
        "act" | "global_action" | "set_ui_state" | "nav_graph" | "navigate_to" | "explore" | "notification" | "share_sheet" => Input,
        "keyboard" | "ime_action" | "focus_navigate" | "screen_reader_nav" | "system_alert" => Input,
        "pinch" | "multi_touch" | "drag_path" | "drag_and_drop" => Input,
        "open_url" | "install" | "apk_check" | "uninstall" | "launch" | "startup_time" | "terminate" | "apps" | "privacy" | "push"
        | "push_readiness" => Apps,
        "app_info" | "tasks" | "window_mode" | "wear" | "intent" | "app_links" => Apps,
        "app_state" | "wait_for_app_state" | "background_app" | "crash_app" => Apps,
        // AutoMobile's prototype agent inserted at launch (#2528).
        "prototype_launch" => Apps,
        "ctrlproxy" => Apps,
        // Android's users and system properties (#2474).
        "users" | "getprop" | "setprop" => Settings,
        "widgets" => Apps,
        "appearance"
        | "location"
        | "status_bar"
        | "clear_status_bar"
        | "content_size"
        | "increase_contrast"
        | "accessibility"
        | "accessibility_reset"
        | "dynamic_island"
        | "backlight"
        | "keyboard_language"
        | "hardware_keyboard"
        | "keyboard_layout"
        | "memory_warning"
        | "notify"
        | "carplay"
        | "vehicle"
        | "car_start"
        | "car_stop"
        | "car_prepare"
        | "battery"
        | "phone_call"
        | "audio_event"
        | "sms"
        | "environment"
        | "device_finish"
        | "location_route" => Settings,
        // Simulated conditions (#165).
        "fault"
        | "fault_state"
        | "integrity"
        | "manufacturer_profile"
        | "app_compat"
        | "app_ops"
        | "notification_policy"
        | "notifications"
        | "notifications_watch"
        | "notification_post" => Settings,
        "display_density" => Settings,
        "settings" | "system" | "clock" | "ime" => Settings,
        "screen_awake" => Settings,
        "device_resources" => Settings,
        "content" => Settings,
        "seed" => Settings,
        "connectivity" => Settings,
        "ble_peripheral" => Settings,
        "jobs" | "alarms" => Debug,
        "display_profile" => Settings,
        "screen_lock" => Settings,
        "haptics" => Debug,
        "prototype" | "prototype_export" | "prototype_run" | "prototype_stamp" => Debug,
        "keyboard_profiles" => Input,
        // Beside `type`, which pastes through the same clipboard.
        "clipboard_get" | "clipboard_set" => Input,
        "locale" => Settings,
        "add_media" => Settings,
        "add_files" => Files,
        "ca_debug" | "ca_debug_state" | "exec" | "processes" | "kill" | "connections" | "traffic" | "mem_leaks" | "mem_heap"
        | "mem_vmmap" | "mem_history" | "mem_meminfo" | "mem_alloc_sites" | "hang_watch" | "memory" | "crash_reports"
        | "failures_watch" | "stand_ins" | "console" => Debug,
        "containers" | "ls" | "read" | "write" | "rm" | "du" | "clear_container" | "push_file" | "pull_file" | "defaults_read"
        | "defaults_write" | "reset_keychain" | "keychain_items" | "keystore" | "app_export" | "app_import" => Files,
        // An app's databases are files in its containers, reached as `ls` and `read` reach them.
        "db_list" | "db_tables" | "db_query" | "db_exec" => Files,
        "prefs_stores" | "prefs_read" | "prefs_write" | "prefs_delete" | "prefs_batch" | "prefs_watch" => Prefs,
        "network_shape"
        | "network_state"
        | "network_flows"
        | "network_stats"
        | "network_har"
        | "network_replay"
        | "network_mock"
        | "network_mocks"
        | "network_breakpoints"
        | "network_paused"
        | "network_release"
        | "network_inspect"
        | "network_clear"
        | "port_reverse"
        | "network_env"
        | "cellular" => Network,
        "certs" | "cert_install" | "cert_remove" | "inspect_ca" => Network,
        "audio_state"
        | "audio_volume"
        | "media_session"
        | "audio_route"
        | "audio_capture_start"
        | "audio_capture_stop"
        | "audio_mute"
        | "mic_source"
        | "audio_transcribe"
        | "audio_synthesize"
        | "audio_wait" => Audio,
        "stream_start" | "stream_status" | "stream_stop" | "streams" => Stream,
        "camera_sources" | "camera_link" | "camera_unlink" | "camera_links" => Camera,
        m if crate::perf::is_method(m) || crate::trace::is_method(m) => Perf,
        "touch_latency" => Perf,
        m if crate::record::is_method(m) => Record,
        _ => return None,
    })
}

/// The methods a general agent needs to drive a device: find and boot it, see its screen, touch,
/// type and press buttons, install and run an app, read its logs. The MCP server's default
/// toolset (`core`), with its device view.
pub const CORE: &[&str] = &[
    "devices",
    "boot",
    "shutdown",
    "info",
    "screen",
    "screenshot",
    "tap",
    "swipe",
    "type",
    "key",
    "button",
    "rotate",
    "open_url",
    "install",
    "uninstall",
    "launch",
    "terminate",
    "apps",
    "logs",
    "appearance",
    "location",
];

/// Whether `farm_ceiling` with these parameters sets a limit; with none given it only reads them.
pub fn sets_farm_limits(p: &serde_json::Value) -> bool {
    ["ceiling", "android", "ios", "android_vcpus", "android_boots", "ios_boots", "by_form_factor", "sleep_hold"]
        .iter()
        .any(|k| p.get(k).is_some_and(|v| !v.is_null()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::METHODS;

    /// The tooling policy and pins read with nothing to change and set otherwise (#863).
    #[test]
    fn tooling_policy_and_pin_read_until_they_set() {
        use serde_json::json;
        assert_eq!(call_effect("privacy", &json!({"action": "read", "bundle_id": "a.b"})), Some(Effect::Read));
        assert_eq!(call_effect("privacy", &json!({"action": "deny", "service": "camera"})), Some(Effect::Set));
        assert_eq!(call_effect("install", &json!({"path": "/a.apk", "allow_destructive_recovery": true})), Some(Effect::Destroy));
        assert_eq!(call_effect("install", &json!({"path": "/a.apk", "allow_destructive_recovery": false})), effect("install"));
        assert_eq!(call_effect("install", &json!({"existing": "com.a", "reset_data": true})), Some(Effect::Destroy));
        assert_eq!(call_effect("install", &json!({"existing": "com.a"})), effect("install"));
        assert_eq!(effect("recording_track_import"), Some(Effect::Destroy), "the hints are the worst it can do");
        assert_eq!(call_effect("recording_track_import", &json!({"id": "r", "replace": true})), Some(Effect::Destroy));
        for p in [json!({"id": "r"}), json!({"id": "r", "replace": false}), json!({"id": "r", "replace": null})] {
            assert_eq!(call_effect("recording_track_import", &p), Some(Effect::Set), "{p}");
        }
        assert_eq!(call_effect("prototype_export", &json!({"id": "home", "format": "web"})), Some(Effect::Read));
        assert_eq!(call_effect("prototype_export", &json!({"id": "home", "path": "/tmp/a"})), effect("prototype_export"));
        assert_eq!(call_effect("prototype_export", &json!({"spec": "/tmp/a"})), effect("prototype_export"));
        assert_eq!(call_effect("tooling_policy", &json!({})), Some(Effect::Read));
        assert_eq!(call_effect("tooling_policy", &json!({"download": null})), Some(Effect::Read));
        assert_eq!(call_effect("tooling_policy", &json!({"apply": "never"})), Some(Effect::Set));
        assert_eq!(call_effect("tooling_policy", &json!({"snapshot_lock": true})), Some(Effect::Set));
        assert_eq!(call_effect("tooling_pin", &json!({})), Some(Effect::Read));
        assert_eq!(call_effect("tooling_pin", &json!({"item": "platform-tools", "unpin": true})), Some(Effect::Set));
    }

    /// `logs` reads, until `stop_stream: true` stops the device's kept stream.
    #[test]
    fn logs_with_stop_stream_sets() {
        use serde_json::json;
        assert_eq!(call_effect("logs", &json!({"device": "d"})), Some(Effect::Read));
        assert_eq!(call_effect("logs", &json!({"device": "d", "stop_stream": false})), Some(Effect::Read));
        assert_eq!(call_effect("logs", &json!({"device": "d", "stop_stream": null})), Some(Effect::Read));
        assert_eq!(call_effect("logs", &json!({"device": "d", "stop_stream": true})), Some(Effect::Set));
        assert_eq!(call_effect("logs", &json!({"device": "d", "clear": false})), Some(Effect::Read));
        assert_eq!(call_effect("logs", &json!({"device": "d", "clear": true})), Some(Effect::Destroy));
    }

    /// `observe` and `watch` read, until `watch {stop: true}` ends the device's shared feed.
    #[test]
    fn watch_with_stop_sets() {
        use serde_json::json;
        assert_eq!(call_effect("observe", &json!({"device": "d"})), Some(Effect::Read));
        assert_eq!(call_effect("observe", &json!({"device": "d", "stop": true})), Some(Effect::Read));
        assert_eq!(call_effect("watch", &json!({"device": "d"})), Some(Effect::Read));
        assert_eq!(call_effect("watch", &json!({"device": "d", "cursor": "1:0", "stop": false})), Some(Effect::Read));
        assert_eq!(call_effect("watch", &json!({"device": "d", "cursor": "1:0", "stop": null})), Some(Effect::Read));
        assert_eq!(call_effect("watch", &json!({"device": "d", "cursor": "1:0", "stop": true})), Some(Effect::Set));
        assert_eq!(call_effect("observe_stop", &json!({"device": "d"})), Some(Effect::Set));
        assert_eq!(call_effect("observe", &json!({"device": "d", "automation": "report"})), Some(Effect::Read));
        assert_eq!(call_effect("observe", &json!({"device": "d", "automation": "off"})), Some(Effect::Read));
        assert_eq!(call_effect("observe", &json!({"device": "d", "automation": "assert"})), Some(Effect::Set));
        assert_eq!(call_effect("watch", &json!({"device": "d", "cursor": "1:0", "automation": "assert"})), Some(Effect::Set));
    }

    /// `ui_updates` reads, until `relaunch: true` lets it terminate and launch the app (#738): then
    /// it is `launch`'s class, which a read-only client can't call.
    #[test]
    fn ui_updates_with_relaunch_is_in_launch_class() {
        use serde_json::json;
        assert_eq!(call_effect("ui_updates", &json!({"app": "a"})), Some(Effect::Read));
        assert_eq!(call_effect("ui_updates", &json!({"app": "a", "relaunch": false})), Some(Effect::Read));
        assert_eq!(call_effect("ui_updates", &json!({"app": "a", "relaunch": null})), Some(Effect::Read));
        assert_eq!(call_effect("ui_updates", &json!({"app": "a", "relaunch": true})), Some(Effect::Danger));
        assert_eq!(call_effect("ui_updates", &json!({"relaunch": true})), effect("launch"));
    }

    #[test]
    fn tooling_xcode_reads_pins_and_destroys_by_call() {
        use serde_json::json;
        assert_eq!(effect("tooling_xcode"), Some(Effect::Destroy));
        let e = |p| call_effect("tooling_xcode", &p);
        assert_eq!(e(json!({})), Some(Effect::Read));
        assert_eq!(e(json!({"action": "list"})), Some(Effect::Read));
        assert_eq!(e(json!({"prepare": "plan", "select": true})), Some(Effect::Read));
        assert_eq!(e(json!({"action": "remove", "version": "16.2", "dry_run": true})), Some(Effect::Read));
        assert_eq!(e(json!({"developer_dir": "/x"})), Some(Effect::Set));
        assert_eq!(e(json!({"unpin": true})), Some(Effect::Set));
        assert_eq!(e(json!({"action": "install", "version": "26.4", "xip": "/x/Xcode_26.4.xip"})), Some(Effect::Act));
        assert_ne!(e(json!({"action": "remove", "version": "16.2"})), Some(Effect::Read));
        assert_ne!(e(json!({"action": "remove", "version": "16.2"})), Some(Effect::Set));
    }

    #[test]
    fn every_method_has_an_effect_and_a_group() {
        let unclassified: Vec<&str> = METHODS.iter().map(|(m, ..)| *m).filter(|m| effect(m).is_none()).collect();
        assert!(unclassified.is_empty(), "classify these in `effect` in catalog.rs: {unclassified:?}");
        let unplaced: Vec<&str> = METHODS.iter().map(|(m, ..)| *m).filter(|m| group(m).is_none()).collect();
        assert!(unplaced.is_empty(), "place these in `group` in catalog.rs: {unplaced:?}");
        for m in CORE {
            assert!(METHODS.iter().any(|(name, ..)| name == m), "{m} is not a method");
        }
        for g in Group::ALL {
            assert_eq!(Group::from_name(g.name()), Some(g));
            assert!(METHODS.iter().any(|(m, ..)| group(m) == Some(g)), "{g:?} is empty");
        }
        // A rename changes state, as a clone does: never read-only, never in the core toolset.
        assert_eq!((effect("rename"), effect("clone")), (Some(Effect::Act), Some(Effect::Act)));
        assert!(group("rename") == Some(Group::Lifecycle) && !CORE.contains(&"rename"));
        // A farm's tools, kept out of `core`'s tools/list (#653).
        for m in ["park", "unpark"] {
            assert!(group(m) == Some(Group::Lifecycle) && !CORE.contains(&m) && effect(m) == Some(Effect::Set), "{m}");
        }
        assert_eq!(effect("a_new_method"), None);
    }

    #[test]
    fn what_destroys_runs_code_or_overwrites_is_destructive() {
        for m in [
            "delete",
            "erase",
            "kill",
            "clear_container",
            "reset_keychain",
            "keychain_items",
            "keystore",
            "shutdown",
            "uninstall",
            "terminate",
            "rm",
            "write",
            "defaults_write",
            "prefs_write",
            "prefs_delete",
            "prefs_batch",
            "db_exec",
            "exec",
            "launch",
            "push",
            "network_shape",
            "network_inspect",
            "console",
            "audio_capture_start",
            "export",
            "stream_start",
            "stream_stop",
            "locale",
        ] {
            let e = effect(m).expect(m);
            assert!(e.destructive() && !e.read_only(), "{m}");
        }
        for m in ["devices", "screenshot", "logs", "processes", "prefs_read", "mem_leaks", "db_list", "db_tables", "db_query"] {
            assert!(effect(m).is_some_and(Effect::read_only), "{m}");
        }
        assert!(!effect("tap").expect("tap").idempotent() && effect("appearance").expect("appearance").idempotent());
        assert!(open_world("open_url") && open_world("stream_start") && !open_world("tap") && !open_world("stream_status"));
        assert!(open_world("tooling_setup_plan") && open_world("tooling_xcode"));
        assert!(open_world("tooling_check") && !open_world("tooling_inventory"));
        assert!(open_world("tooling_stage") && open_world("tooling_apply") && !open_world("tooling_rollback"));
    }
}
