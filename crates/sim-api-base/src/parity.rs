//! What the two backends of a method may answer differently: `simee-api`'s `backend::parity_ignored`.

/// The fields of `method`'s result that legitimately differ between its two paths, which the
/// parity harness leaves out of its comparison (`sim_core::backend::parity_diff`): the image
/// bytes of a screenshot (compared by pixels instead), and where they went; what only one path
/// of `foreground` reads.
pub fn parity_ignored(method: &str) -> &'static [&'static str] {
    match method {
        "screenshot" => &["png", "jpeg", "raw", "hash", "path", "captured_ns"],
        // How long each waited and how many changes it saw: the paths poll at different rates and
        // count different frames (every window vs the app's). Which app stock counted is its own.
        "wait_idle" => &["waited_ms", "frames", "polls", "bundle_id", "first_frame_ms", "ignored"],
        // What each path ran: `am`'s or `pm`'s command lines, or the agent's binder calls.
        "intent" => &["command"],
        // Which process the app got: each path starts it anew.
        "launch" => &["pid"],
        "app_links" => &["commands"],
        // How long each took and each one's own bookkeeping: its processes and runtime, Gradle's command line and
        // reports, what it printed, notes (stock's says an assumption failure reads as ignored), and a failure's stack frames
        // (each runtime's own: the e2e test compares their first lines, the throwable and its message).
        // How long each took, which device had which class, and a stack's own times.
        "android_test" => &["duration_ms", "list_ms", "install_ms", "devices", "stack"],
        "host_test" => &[
            "duration_ms",
            "prepare_ms",
            "prepared_with",
            "output",
            "output_truncated",
            "runtime",
            "pids",
            "shards",
            "jobs",
            "bazel",
            "gradle",
            "notes",
            "timeout_s",
            "current",
            "stack",
        ],
        // The `content` command line, or the provider call the agent made.
        "content" => &["command"],
        // What each path ran, and the media store's row ids (each run adds new rows).
        "add_files" => &["commands", "scan", "uri", "name", "device_path"],
        // The `ime` command lines, or the input_method shell commands the agent ran.
        "ime" => &["commands"],
        // The guest's and the host's clocks, read a moment apart by each path.
        "clock" => &["epoch_s", "host_epoch_s", "skew_s"],
        // iOS's stock tools have no source for the interface orientation or the App Switcher.
        "foreground" => &["orientation", "app_switcher"],
        // Timings and how many reads each took (#2485).
        "settle" => {
            &["settle_s", "ui_s", "cpu_pct", "foreground_cpu_pct", "background_cpu_pct", "cpu_s", "background_cpu_s", "procs", "trace"]
        }
        // dumpsys names no keyboard window and no key label; each path says what it sent.
        "keyboard" => &["window", "return_label"],
        "ime_action" => &["via"],
        // A dump names windows and nodes its own way, and its text fields carry no description of their own.
        "focus_navigate" => &["path", "focused_element"],
        // No stock command says where TalkBack's focus is.
        "screen_reader_nav" => &["moves", "moved", "changed", "focused", "visited", "note", "focus_error"],
        // Each path's window is timed on the host around its own stream, and kept as its own
        // performance record (#741).
        "ui_updates" => &["duration_ms", "record"],
        // Two recordings are never the same: each its own record, times, size and measurements.
        "trace_start" => &["trace_id", "started_ms"],
        "trace" => &["id", "t0", "t1", "bytes", "dir", "artifact", "summary"],
        // Each path presses its own way, and names windows and nodes its own way: the reader's window ids and
        // source node keys, or a dump's hashed window ids and path keys (#2431).
        "system_alert" => &["via", "window", "key"],
        // Frame times are each encoder's own: the bytes, segments and the span differ between the paths, and so do the
        // ids, the directory and what only the native path has (a lease and a shared encoder).
        "record_start" => &[
            "id",
            "dir",
            "lease_token",
            "lease_s",
            "shared_encoder",
            "fps",
            "max_size",
            "bitrate",
            "size",
            "segment_s",
            "screen_note",
            "reason",
        ],
        "record_stop" => {
            &["id", "dir", "bytes", "span", "video", "clock", "tracks", "warnings", "origin", "created", "updated", "keep", "markers"]
        }
        // How long each path took, and which report it found (the same one, read the same way).
        // A dump names windows and nodes its own way, and takes longer.
        "wait_for" => &["waited_ms", "polls", "target"],
        "set_ui_state" | "notification" => &["waited_ms"],
        "wait_for_app_state" | "background_app" => &["waited_ms"],
        // A crash is of a new process each run: its pid and report differ.
        "crash_app" => &["waited_ms", "pid", "report"],
        // Each start is a new xcodebuild with its own pid, wait and log file (#2458); a status
        // probe forwards a free host port of its own (#3324).
        "ctrlproxy" => &["pid", "waited_ms", "log", "probe_port"],
        _ => &[],
    }
}
