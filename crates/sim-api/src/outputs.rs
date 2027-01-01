//! What each method returns, as a JSON Schema, for front ends that describe a method's result (the
//! MCP server's output schemas).
//!
//! [`OUTPUTS`] writes each result in a short type grammar, the way [`METHODS`]
//! writes parameters:
//!
//! ```text
//! null | string | integer | number | boolean | object | any
//!                                                      a JSON type (object: any object; any: anything)
//! "a"|"b"                                              one of these strings
//! [T]                                                  an array of T
//! {name: T, other?: T, "1s": T}                        an object; `?` keys may be missing
//! {*: T}                                               an object of T, keys unknown
//! {...@name, more: T}                                  the fields of a shared part, and more
//! @name                                                a shared type from DEFS
//! A | B                                                either
//! ```
//!
//! The objects are open (a result may grow a key before its schema does), and a key is required
//! only where every platform always sets it. A method's result that differs by platform is the
//! union of them (`rotate`: `{orientation}` on iOS, `{rotation, note?}` on Android).
//!
//! `integer` is a promise the generated clients decode by (#5971: Go's `int64`), so it is only for a value
//! the server keeps in an integer: a count, bytes, a port, a pid, a whole `*_ms`. A duration measured as a
//! fraction, a rate, a percentage and a point on a screen are `number`.

use serde_json::{Map, Value, json};

use crate::METHODS;

/// Shared types, by name.
const DEFS: &[(&str, &str)] = &[
    // An element of a recording's screen (`sim_plan::screens::Element`).
    ("screen_element", "{role: string, id?: string, text?: string, value?: string, checked?: boolean, disabled?: boolean}"),
    // A box in the pixels `tap` takes (`sim_a11y::Bounds`).
    ("bounds", "{x: integer, y: integer, width: integer, height: integer}"),
    // What a session asked for (`sim_core::broker::requirement::Requirement`): `hardware` and `os` have one of their keys.
    (
        "requirement",
        r#"{platform: "android"|"ios", form_factor?: string, sub_platform?: string, hardware?: {exact?: string, family?: string, archetype?: string},
            os?: {exact?: string, major?: integer, minimum?: string, api_level?: integer, api_level_min?: integer}, apps?: [string], state?: string}"#,
    ),
    // A session's receipt (`sim_core::broker::receipt::SessionReceipt`).
    (
        "receipt",
        r#"{session: string, profile: string, owner?: string, label?: string,
            acquisition?: {admission: "reuse"|"create", verdict?: string, reasons?: [string], outcome: "pending"|"ready"|"failed",
                started_at_ms: integer, completed_at_ms?: integer, queue_ms?: integer, admission_wait_ms?: integer, create_ms?: integer, boot_ms?: integer,
                settle_ms?: integer, ready_ms?: integer, restore_ms?: integer, apps_ms?: integer, total_ms?: integer,
                baseline?: {name: string, kind: "snapshot"|"golden", golden?: string},
                profile?: {name: "slim"|"slim-wallpaper"|"automobile"|"none", from: "golden"|"request", error?: string},
                earlier_profiles?: {names: ["slim"|"slim-wallpaper"|"automobile"], error?: string}, device_type?: string, api_level?: integer,
                reset_baseline?: {kind: "created"|"recorded"|"admission"|"no_baseline", unverified?: boolean, error?: string}},
            release?: {disposition: string, outcome: string, revert: {reverted: integer, diverged: integer, revert_failed: integer},
                phases?: {*: integer}, total_ms?: integer, retired?: boolean, fallback_reason?: string, started_at_ms: integer, completed_at_ms?: integer}}"#,
    ),
    // What a `session_close`'s reset couldn't put back.
    ("reset_left", "{missing: [string]|null, failed: [{step: string, target: string, error: string}]|null}"),
    // A running device as `farm_status` lists it; `kind`, `cpu_pct` and `footprint_bytes` where the process table is read, `vcpus` on Android.
    (
        "farm_device",
        r#"{id: string, name?: string, platform?: string|null, form_factor?: string|null, kind?: "simulator"|"emu"|"emulator"|null, cpu_pct?: @rate|null,
            footprint_bytes?: integer|null, vcpus?: integer|null}"#,
    ),
    // What an accessibility audit found on one element (`sim_a11y::audit::Finding`); `size` is [width, height] in whole dp or pt.
    (
        "audit_finding",
        r#"{rule: string, severity: "error"|"warning"|"info", criterion: string, node: string, message: string, size?: [integer],
            contrast?: {ratio: number, required: number, foreground: string, background: string}, fingerprint: string}"#,
    ),
    // A recording's video, live, being finished or complete.
    (
        "video",
        "{state?: string, codec?: string|null, width?: integer|null, height?: integer|null, fps_max?: integer|null, max_size?: integer|null, units?: integer,
            keyframes?: integer, heartbeats?: integer, dropped?: integer, segments?: integer, bytes?: integer|null, shared_encoder?: boolean, progress?: number}",
    ),
    (
        "storage_item",
        r#"{platform: "android"|"ios"|null, kind: "device"|"image"|"runtime"|"snapshot"|"recording"|"cache"|null, source: string, id: string,
            name: string, path?: string, bytes?: integer, private_bytes?: integer, last_used_unix?: integer, last_used_from?: "inventory"|"mtime"|"simee", in_use: boolean|null,
            in_use_by?: [string], depends_on?: string, depends_on_installed?: boolean, used_by?: [string], linked?: [string], kept: boolean,
            created_by?: string, broken?: string, home?: string, reclaimable?: boolean, protected?: string,
            action?: "delete"|"remove_stub"|"recording_delete"|"tooling_cleanup"}"#,
    ),
    (
        "apple_inventory",
        r#"{platform: "ios", developer_dir?: object, xcode_select?: string|null,
            helpers?: [{name: string, path: string|null, version: string|null, for: string, found: boolean}],
            device_sets: [{path: string, sources: [string], exists: boolean, devices?: integer, booted?: integer, error?: string}],
            items: [{kind: "xcode"|"sim_runtime"|"sim_device"|"ios_golden", id: string, path: string|null, revision?: string|null, bytes?: integer,
                last_used_unix?: integer, referenced_by: [object], in_use: boolean|null, in_use_by: [string], managed: boolean, device_specific?: boolean|null,
                image_kind?: string|null, image_path?: string|null, note?: string}],
            mismatches: [@sdk_match], totals: {*: {count: integer, bytes?: integer}}, bytes?: integer, errors?: [string],
            scoped_to?: ["ios"|"tvos"|"watchos"|"visionos"], scoped_by?: "os"|"SIMEE_APPLE_OSES"}"#,
    ),
    (
        "apple_check",
        r#"{platform: "ios", updates: integer, mismatches: integer, matches: [@sdk_match],
            items: [{kind: "xcode"|"sim_runtime", id: string, installed: string|null, status: "up_to_date"|"update"|"ahead"|"unknown",
                newest?: object, channel?: string, reason?: string, fix?: string}], note?: string, published_unknown?: string, errors?: [string],
            xcodes?: [@xcode_first_run], scoped_to?: ["ios"|"tvos"|"watchos"|"visionos"], scoped_by?: "os"|"SIMEE_APPLE_OSES"}"#,
    ),
    // An installed Xcode and what of its setup needs root (#6016), null where it couldn't be asked.
    (
        "xcode_first_run",
        "{app: string, version: string|null, license_accepted: boolean|null, first_launch_done: boolean|null, needs_root: boolean|null}",
    ),
    (
        "sdk_match",
        r#"{xcode: string, sdk?: string, platform?: string|null, sdk_build?: string, runtime?: string|null,
            status: "match"|"substitute"|"missing"|"unknown", installed?: [object], reason?: string, fix?: string,
            served_by?: string, published?: boolean, fix_unverified?: boolean}"#,
    ),
    // fault and fault_state (#165): each value as the device reports it, null where it can't say.
    (
        "fault_state_fields",
        r#"active: [string], doze: boolean|null, idle_state: string|null, battery_saver: boolean|null, data_saver: boolean|null,
            thermal_override: boolean|null, thermal_status: string|null, always_finish_activities: boolean|null,
            storage: {total_bytes: integer, free_bytes: integer}|null, ballast_bytes: integer|null,
            selinux: string|null, data_readonly: boolean|null, memory_pressure_mb: integer|null,
            packages: [{package: string, bucket: string|null, bucket_before: string|null, bucket_set: boolean, inactive: boolean|null,
            disabled: boolean|null, hidden: boolean|null, hibernated: boolean|null,
            ops_before: [{op: string, uid: boolean, mode: string}], revoked: [string]}],
            profiles?: [{id: string, description: string, steps: [string], gaps: string, evidence: string, source: string|null}],
            not_reproduced?: [string]"#,
    ),
    ("device", "{...@device_fields}"),
    ("lease", "{owner: string, session?: string, expires_in_s: integer, persist: boolean}"),
    (
        "device_fields",
        r#"udid: string, name: string, state: string, runtime_id: string, device_type_id: string, available: boolean,
            platform: "ios"|"android", form_factor: string|null, sub_platform: string|null,
            runner: "stock"|"simee"|null"#,
    ),
    (
        "admission",
        r#"{verdict: "admit"|"hold"|"backoff", reasons: [string], predicted: {subject?: string, devices?: integer, admissible?: integer,
            costs?: [object], boot_cpu_pct?: number, idle_cpu_pct?: number, boot_memory_bytes?: integer, idle_memory_bytes?: integer,
            memory_used_pct?: object|null, memory_available_bytes?: object|null, load?: object|null, cpu_idle_pct?: object|null}, host_basis?: string}"#,
    ),
    (
        "scene_fields",
        r#"revision: integer, camera: {yaw: number, pitch: number, zoom: number, pan_x: number, pan_y: number, one_to_one: number, lens_mm: number, focus: string|number|object, f_number: number|null},
            devices: {*: {flip: boolean, spin: number, hinge?: number}}, duration_ms: integer|null, ease: string|null, views: [string],
            members: [string], layout: string, positions: {*: {x_mm: number, z_mm: number}}, layouts: [string],
            arranged?: [{device: string, x_mm: number, z_mm: number, yaw: number, size_mm: [number]}], arranged_error?: string"#,
    ),
    ("scene", "{...@scene_fields}"),
    (
        "scene_point",
        r#"{device: string, at: [number], on_screen: boolean, scene_revision: integer, uv?: [number], x?: number, y?: number,
            screen?: {width: number, height: number, display: "main"|"inner"|"outer"}}"#,
    ),
    ("pacing", "{waited_s?: number, timed_out?: boolean, canceled?: boolean, steps?: [object]}"),
    ("rate", r#"{"1s": number|null, "1m": number|null}"#),
    (
        "usage",
        "{kind?: \"simulator\"|\"emu\"|\"emulator\", id: string, pid?: integer, pids: integer, cpu_pct: @rate, resident_bytes: integer|null,
            footprint_bytes: integer|null, guest_ram_resident_bytes?: integer|null, disk_read_bytes_per_s: @rate, disk_write_bytes_per_s: @rate, energy_w: @rate|null,
            name?: string, platform?: string, form_factor?: string|null, sub_platform?: string|null, links?: [string]}",
    ),
    (
        "profile",
        r#"{platform: string, form_factor: string, sub_platform: string|null, width: number, height: number,
            density: {unit: "dpi"|"scale", value: number}, shape: string,
            fold: {angle: number, folded_width: number, folded_height: number}|null, inputs: [string]}"#,
    ),
    ("store", "{id: string, kind: string, name: string, bundle_id: string, platform: string}"),
    (
        "camera_link",
        r#"{device: string, platform: string, facing: "back"|"front", source: string, name?: string, live?: string|null,
            state: "linked"|"saved"|"relinked"|"unsaved"|"off"|"source missing"|"permission missing", fix?: string}"#,
    ),
    (
        "link",
        r#"{id: string, kind: "watch-phone"|"car-phone"|"headset-phone"|"network", mechanism: string,
            state: "pending"|"active"|"broken", reason: string, since: string|null, active: boolean|null,
            members: [{device: string, name: string|null, platform: "ios"|"android", role: string, running: boolean}],
            forwards?: [{device: string, port: integer, host_port: integer|null}]}"#,
    ),
    (
        "link_hint",
        r#"{kind: string, role: string, mechanism?: string,
            peers: [{platform: string, name: string, role: string, form_factor?: string, runtime?: string}]}"#,
    ),
    (
        "perf_record_fields",
        r#"id: string, kind: string, device: string, platform: "ios"|"android", app?: string|null, t0: integer, t1: integer,
            tool: string, tool_version?: string|null, format: string, bytes: integer, path: string, open_with?: string|null,
            summary?: any, dir?: string, artifact?: string"#,
    ),
    ("perf_record", "{...@perf_record_fields}"),
    (
        "mem_artifact_fields",
        r#"id: string, device: string, platform: "ios"|"android", app: string|null, kind: "hprof"|"memgraph"|"mem_report",
            tool: string, format: string, time: integer, bytes: integer, file: string, path: string, summary?: any,
            evicted?: [string]"#,
    ),
    ("mem_artifact", "{...@mem_artifact_fields}"),
    ("perf_retention", "{raw_h: integer, mid_d: integer, long_d: integer, records_gb: number}"),
    ("prefs_change", r#"store: string, visible: "now"|"after_relaunch", app: "untouched"|"stopped"|"relaunched", note?: string"#),
    ("frame", "{address: string, symbol: string, image?: string, source?: string}"),
    // One method of a `method_trace` window (#723).
    (
        "trace_node",
        "{name: string, signature: string, file: string|null, calls: integer, total_ms: number, self_ms: number, cpu_ms: number,
            threads: [string]}",
    ),
    // One WebSocket message or control frame after a `101` (#3202); a payload is a `body`.
    (
        "ws_frame",
        r#"{at_ms: integer, dir: "up"|"down", opcode: "text"|"binary"|"ping"|"pong"|"close"|"invalid", size: integer, fragments: integer,
            compressed?: boolean, close_code?: integer, error?: string, payload_dropped?: boolean, body?: @body}"#,
    ),
    ("flow", r#"{started: integer, started_ms: integer, seq: integer, proxy_id: integer, method: string, host: string, port: integer, outcome: string,
            bytes_up: integer, bytes_down: integer, millis: integer, status?: integer, scheme?: string, path?: string, url?: string,
            protocol?: string, request_headers?: [[string]], response_headers?: [[string]], request_body_size?: integer,
            response_body_size?: integer, content_type?: string, ttfb_ms?: integer, request_body?: @body, response_body?: @body,
            inspect?: "decrypted"|"plain"|"pinned"|"passthrough", inspect_note?: string, mocked?: string, breakpoint?: string, replay_of?: integer,
            pid?: integer, process?: string, bundle_id?: string, client_port?: integer,
            ws_frames?: [@ws_frame], ws_dropped?: integer, ws_open?: boolean, ws_next?: integer}"#),
    // A request or response body HTTPS inspection kept (#182): `data` is UTF-8 text or base64.
    ("body", r#"{content_type?: string, size: integer, truncated: boolean, encoding: "utf8"|"base64", data: string, decoded?: string}"#),
    (
        "record",
        "{id: string, kind: string, device: string, platform: string, app: string|null, t0: integer, t1: integer, tool: string,
            tool_version: string|null, format: string, bytes: integer, path: string, file: string, open_with: string|null,
            summary: object}",
    ),
    (
        "mem",
        "pid: integer, process?: string, package?: string|null, identifier?: string, path?: string, physical_footprint_bytes?: integer|null,
            physical_footprint_peak_bytes?: integer|null, warnings?: [string], raw?: string",
    ),
    (
        "shape",
        "{bundle_id?: string, offline: boolean, latency_ms: integer, down_kbps: integer, up_kbps: integer, loss_pct: number, port_base: integer,
            port_count: integer, rules: [{pattern: string, offline: boolean|null, latency_ms: integer|null, down_kbps: integer|null,
            up_kbps: integer|null, loss_pct: number|null}]}",
    ),
    ("net_fail", r#"{kind: "refused"|"dns", host?: string, limit?: integer, duration_s?: number, hits: integer, ended: boolean}"#),
    (
        "stream",
        r#"stream_id: string, device: string, name: string, platform: string, whip_url: string, whip_resource: string|null,
            state: "starting"|"running"|"ended", reason?: string, input: boolean, input_note?: string, level_note?: string, lease_ttl_s: integer, lease_expires_in_s: number,
            stages: [{stage: string, ms: number}], stats: {encoded: integer, sent: integer, heartbeats: integer, keyframes: integer,
            bytes: integer, fps: number|null, bitrate_bps: number|null, bitrate_estimate_bps: integer|null, pli: integer, fir: integer,
            input_events: integer, input_errors: integer, last_input_error?: string}"#,
    ),
    (
        "take",
        r#"id: string, device: string, name: string, dir?: string, elsewhere?: boolean, state: "recording"|"finalizing"|"complete"|"partial", t_ns: integer, keep: boolean,
            shared_encoder: boolean, video: @video|null, span: {t0_ns: integer, t1_ns: integer}, markers: integer, lease_s?: integer|null,
            lease_expires_in_s?: number, warnings: [string], error?: string, files_cursor: integer|null, ...@holding"#,
    ),
    ("hold", "{hold: string, label: string|null, ttl_s: integer, until_unix_ms: integer|null}"),
    // Who holds a recording for a copy (#6298): nothing when nobody ever did.
    (
        "holding",
        "holds?: [{label: string|null, ttl_s: integer, until_unix_ms: integer|null}], holds_expired?: [{label: string|null, ended_unix_ms: integer}], holds_error?: string",
    ),
    (
        "visual_profile",
        "{platform: string, width: number, height: number, density: number, text_size: number|null, theme: string|null}",
    ),
    (
        "recording_summary",
        r#"{id: string, device: string, name: string, platform: "ios"|"android"|null, state: string, origin: object, keep: boolean, label: string|null,
            started_unix_ms: integer, span: {t0_ns: integer, t1_ns: integer}, video: @video|null, markers: integer, warnings: [string]}"#,
    ),
    (
        "finding",
        r#"{x: number, y: number, width: number, height: number, kind: "text"|"large_text"|"component", foreground: string,
            background: string, ratio: number, required: number}"#,
    ),
    (
        "load",
        "cpu_s?: number, background_cpu_s?: number, procs?: integer, cpu_pct?: number|null, background_cpu_pct?: number|null,
            foreground_cpu_pct?: number|null",
    ),
    // `settle {ready: "ui"}` (#2485); `boot {ready: "ui"}` adds the same fields, left out of its
    // schema for the core tools/list's size budget (its description says so).
    (
        "ui_ready",
        r#"ui_ready?: boolean, ui_error?: string, ui_s?: number, backend_used?: "native"|"stock", fallback_reason?: string"#,
    ),
    ("reading", "{property: string, id: string, area_id: integer, status: string, value: any}"),
    ("parked", "{...@parked_fields}"),
    // An iOS golden as `golden_ensure` and `golden_list` return it (#1100).
    (
        "golden",
        "{udid: string, name: string, device_type: string, runtime: string, runtime_build: string, xcode: string|null, created_unix: integer,
            set: string|null, profile?: string|null, valid: boolean, stale_reason: string|null, settled: boolean, unsettled?: {settle_error: string, cpu_pct: number|null,
            foreground_cpu_pct: number|null, busiest: [@busy]}}",
    ),
    // A process of an unsettled boot, by the CPU the settle rule judges (#6023). `boot` lists the same
    // ones as plain objects, for the core tools/list's size budget.
    (
        "busy",
        "{name: string|null, pid: integer, cpu_pct: number}",
    ),
    (
        "parked_fields",
        "device: string, stopped?: integer, procs?: integer, passes?: integer, gone?: integer, frozen?: boolean, stop_ms: number, errors?: [string],
            note?: string",
    ),
];

/// (method, what a successful call returns). `null` is a call with nothing to report.
pub const OUTPUTS: &[(&str, &str)] = &[
    (
        "help",
        "[{method: string, params?: string, doc: string, platforms: [string], physical?: {supported: boolean, reason?: string}}]
            | [{code: string, class: string, retryable: boolean, same_device: boolean, meaning: string}]",
    ),
    (
        "identity",
        "{version: string, build: string, table_hash: string, exe: string|null, env: string, app: string, state_dir: string|null,
            directories: [{name: string, path: string|null, set_by: string}]}",
    ),
    (
        "devtools",
        "{host: {pid: integer, age_ms: integer, version?: integer}, panels?: [{id: string, name: string, summary: string, published: boolean}], panel?: string, snapshot?: object}",
    ),
    (
        "doctor",
        r#"{os: "mac_os"|"linux"|"windows", arch: string, chip: {family: string|null, cpu: string|null, model: string|null, translated: boolean|null}, macos: {version: string|null, build: string|null},
            xcode: {version: string|null, build: string|null, developer_dir: string|null, selected_by: string|null, reason: string|null, tried: [object]|null,
                installed: [@xcode_first_run]|null}, hypervisor: object, health: object|null,
            encoder: {h264: boolean, encoder: string|null, reason: string|null},
            features: [{id: string, name: string, platform: string, on: boolean, reason: string}], floors: [object],
            findings: [{area: string, id: string, status: "ok"|"info"|"warn"|"fail", finding: string,
                fix: {kind: "command", command: string} | {kind: "method", method: string, params: object} | {kind: "doc", doc: string}|null}],
            directories: [{name: string, path: string|null, set_by: string}],
            volumes: [{uses: ["avd"|"sdk"|"state"|"cache"], path: string, kind: string|null, network: boolean|null, free_bytes: integer|null,
                clones: boolean|null, holes: boolean|null, punch: boolean|null, locks: "work"|"refused"|"shared"|null, sockets: boolean|null,
                exec: boolean|null, modes: boolean|null, case_sensitive: boolean|null, rename: boolean|null, fsync: boolean|null,
                write_bytes_per_s: integer|null, largest_device: {name: string, bytes: integer}|null, problem: string|null}],
            summary: {ok: integer, info: integer, warn: integer, fail: integer, ready: boolean, platform: "android"|"ios"|"all"},
            recommended?: {host_class: string, supported: boolean|null, why: string|null, instead: string|null,
                fix: {kind: "command", command: string} | {kind: "method", method: string, params: object} | {kind: "doc", doc: string}|null,
                settings: [{key: "accel"|"gpu"|"renderer_source"|"x11_libs"|"external_memory"|"guest_egl"|"huge_pages"|"memory_mb"|"cores"|"devices_that_fit",
                    value: any, after_fix: any, applied_by_default: boolean, why: string,
                    evidence: {kind: "measured", doc: string} | {kind: "probe", from: string} | {kind: "estimate", from: string},
                    status: "ok"|"info"|"warn"|"fail",
                    fix: {kind: "command", command: string} | {kind: "method", method: string, params: object} | {kind: "doc", doc: string}|null,
                    overridden_by: string|null,
                    pinned: {value: any, file: string, differs: boolean, why: string|null}|null}],
                stock_equivalent: string|null}}"#,
    ),
    (
        "host",
        r#"{snapshot: object, averages: [{window_s: integer, samples: integer, load1: number|null, free_percent: number|null, worst_level: "normal"|"warning"|"critical",
            thermal_samples: {nominal: integer, fair: integer, serious: integer, critical: integer, unknown: integer}, throttle_events: integer|null, battery_samples: integer}], load_trend: string, load1: {now: number, judged: number}|null, cpu_idle_pct: {now: number, judged: number}|null, thermal_state: string|null, thresholds: {max_load_per_cpu: number, min_idle_pct: number, min_free_gb: number, backoff_free_gb: number},
            verdict: {verdict: "admit"|"hold"|"backoff", reason: string, reasons: [string], load_limit: number|null}, reasons: [string],
            hogs: [{process: string, pid: integer, cpu_pct?: number, respawns_per_min: number, since: integer, hint?: string}],
            hogs_unavailable?: string, hogs_note?: string, history_note?: string}"#,
    ),
    (
        "devices_usage",
        "{available: boolean, reason?: string, samples: integer, window_s: @rate, devices: [@usage], simee: @usage, host: object}",
    ),
    (
        "memory_sample",
        "{available: boolean, reason?: string, devices: [{udid: string, footprint_bytes: integer, processes: integer}], host_bytes: integer}",
    ),
    (
        "form_factors",
        "[{form_factor: string, platform: string, supported: boolean, sub_platform?: string|null, label?: string,
            inputs?: [{input: string, label: string}], profile?: @profile, reason?: string}]",
    ),
    (
        "devices",
        "[{...@device_fields, lease?: @lease|null, links?: [object], displays?: [{name: string, kind: string, width: number|null, height: number|null, scale: number|null, on: boolean}], parked?: boolean, parked_since?: string|null,
            remote?: boolean, boot_blocker?: string, golden?: {runtime: string, runtime_build: string, xcode: string|null, created_unix: integer}}]",
    ),
    ("runtimes", "[{identifier: string, name: string, version: string, build: string, available: boolean, platform: string, availability_error?: string, availability_fix?: string, supported_device_types?: [string]}]"),
    // `missing`: the platforms that could not be listed (#5902).
    (
        "devices_partial",
        "{devices: [{...@device_fields, lease?: @lease|null, links?: [object], displays?: [{name: string, kind: string, width: number|null, height: number|null, scale: number|null, on: boolean}], parked?: boolean, parked_since?: string|null,
            remote?: boolean, boot_blocker?: string, golden?: {runtime: string, runtime_build: string, xcode: string|null, created_unix: integer}}], missing: [{platform: \"ios\"|\"android\", error: string}]}",
    ),
    ("runtimes_partial", "{runtimes: [{identifier: string, name: string, version: string, build: string, available: boolean, platform: string, availability_error?: string, availability_fix?: string, supported_device_types?: [string]}], missing: [{platform: \"ios\"|\"android\", error: string}]}"),
    (
        "tooling_inventory",
        r#"@apple_inventory | {platform: "android", sdk_root: string|null, renderer_lib64: string|null, renderer_override_error: string|null,
            renderer_source: {selected: "prebuilt"|"fork"|"override"|null, preference: "prebuilt"|"fork", reason: string|null, skipped: [string], installed: {prebuilt: boolean, fork: [string]}, fork_pin: string|null}|null, avd_homes: [{path: string, sources: [string], exists: boolean}], avd_home_warnings: [string],
            running: [{serial: string, avd: string, pid: integer, emulator: "simee"|"stock"}],
            items: [{kind: "system_image"|"renderer"|"ffmpeg"|"sdk_emulator"|"platform_tools"|"downloads"|"avd"|"orphan_avd_dir"|"golden",
                id: string, path: string, revision?: string, bytes?: integer, last_used_unix?: integer, referenced_by: [object],
                in_use: boolean|null, in_use_by: [string], installed_by?: "simee"|"sdkmanager", managed: boolean, note?: string,
                home?: string, image?: string|null, found?: boolean, usable?: boolean, origin?: "env"|"path", encoders?: {"libvpx-vp9": boolean, audio: string|null}, loaded?: boolean, image_installed?: boolean|null, empty?: boolean,
                entries?: integer, partial?: [string], staged?: [string]}],
            totals: {*: {count: integer, bytes?: integer}}, bytes?: integer, note?: string, apple?: object}"#,
    ),
    (
        "tooling_sdk",
        r#"{setting: {path: string, exists: boolean}|null, sdk_root: string|null, source: string, warnings: [string],
            state_file: string, unreadable?: string, changed?: boolean, note?: string}"#,
    ),
    (
        "tooling_install",
        r#"{platform: "android", method: string, done: integer, needs_confirmation: boolean, results: [object], note?: string, policy_note?: string}"#,
    ),
    (
        "tooling_images",
        r#"{platform: "android", method: "tooling_images", action: "list"|"install"|"remove", abi?: string,
            images?: [{name: string|null, package: string, api: string|null, tag: string|null, abi: string|null, revision?: string|null, bytes?: integer,
                path?: string, in_use: boolean|null, used_by: [string]}],
            project?: {file: string, images: [{name: string, package?: string, installed?: boolean, error?: string}]}, project_error?: string,
            dry_run?: boolean, executed?: boolean, status?: "replanned", plan_token?: string, from_project?: boolean, done?: integer,
            freed_bytes?: integer, needs_confirmation?: boolean, needs_license?: boolean, next?: string, note?: string, license_note?: string,
            policy_note?: string,
            results?: [{image: string, id: string, status: string, reason?: string, path?: string, bytes?: integer, freed_bytes?: integer}]}"#,
    ),
    (
        "tooling_stage",
        r#"{platform: "android", method: string, done: integer, needs_confirmation: boolean, results: [object], note?: string, policy_note?: string, note_emulator?: string,
            scoped_to?: ["ios"|"tvos"|"watchos"|"visionos"], scoped_by?: "os"|"SIMEE_APPLE_OSES"}"#,
    ),
    (
        "tooling_apply",
        r#"{platform: "android", method: string, done: integer, needs_confirmation: boolean, results: [object], note?: string, policy_note?: string, note_emulator?: string}"#,
    ),
    (
        "tooling_rollback",
        r#"{platform: "android", method: string, done: integer, needs_confirmation: boolean, results: [object], note?: string, policy_note?: string, note_emulator?: string}"#,
    ),
    (
        "storage",
        r#"{items: [@storage_item], totals: {*: {count: integer, bytes?: integer, private_bytes: integer, reclaimable_bytes?: integer}}, bytes?: integer, private_bytes: integer,
            reclaimable_bytes?: integer, sizes?: boolean, suggestions: [{title: string, rule: object, count: integer, bytes: integer}], note: string, notes: [string], now_unix: integer,
            runtime_advice?: [{kind: string, title: string, bytes?: integer, mounted_bytes?: integer, estimate: boolean, overlaps?: string, ids: [string], how: string}]}"#,
    ),
    (
        "reclaim",
        r#"{dry_run: boolean, rule: object, plan_token: string, selected: [@storage_item],
            kept: [{id: string, name: string, kind: string|null, platform: string|null, bytes: integer|null, why: string}],
            count: integer, reclaimable_bytes: integer, note: string, notes: [string], unknown?: [string], next?: string,
            status?: "replanned", executed?: boolean, needs_confirmation?: boolean, done?: integer, freed_bytes?: integer,
            results?: [{id: string, kind: string|null, platform: string|null, action: "delete"|"remove_stub"|"recording_delete"|"tooling_cleanup",
                status: string, reason?: string, freed_bytes?: integer}]}"#,
    ),
    ("storage_mark", r#"{changed: boolean, marks: {*: {kept?: boolean, created_by?: string}}, path: string}"#),
    (
        "tooling_cleanup",
        r#"{platform: "android", method: string, dry_run: boolean, executed?: boolean, status?: "replanned", plan_token: string,
            candidates: [{step: "compact"|"delete", kind: "system_image"|"renderer"|"golden"|"orphan_avd_dir"|"avd"|"staged"|"previous"|"partial_download",
                id: string, path: string, bytes?: integer, reason: string, device: boolean, policy_id: string, last_used_unix?: integer, home?: string}],
            kept: [{kind: string, id: string, path: string, why: string}], avd_homes: [object], avd_home_warnings: [string],
            reclaimable_bytes: integer, compactable_bytes: integer, device_bytes: integer,
            next?: string, done?: integer, already_done?: integer, new_since_plan?: [string], freed_bytes?: integer, needs_confirmation?: boolean,
            results?: [{id: string, kind: string, step: string, path: string, status: string, reason?: string, freed_bytes?: integer}],
            note?: string, policy_note?: string}"#,
    ),
    (
        "tooling_check",
        r#"@apple_check | {platform: "android", checked_at: integer, host?: string, channel?: string, offline?: boolean, stale: boolean, stale_reason?: string,
            updates: integer, manifests?: [{url: string, age_secs: integer|null}], errors?: [string],
            items: [{kind: "system_image"|"platform_tools"|"renderer", id: string, installed: string|null, installed_by?: "simee"|"sdkmanager",
                status: "up_to_date"|"update"|"ahead"|"unknown", channel: string, channel_from: "install"|"setting", pinned: boolean,
                newest?: {revision: string, channel: string, archive_bytes: integer}, license?: string, reason?: string, note?: string}],
            note?: string, apple?: object}"#,
    ),
    (
        "tooling_policy",
        r#"{policy: {download: "ask"|"auto"|"never", apply: "ask"|"auto"|"never", delete: "ask"|"auto"|"never", window: string|null},
            effective: {download: string, apply: string, delete: string},
            lock: {path: string, exists: boolean, packages: integer|null, error?: string,
                drift?: [{id: string, locked: string, installed: string|null, kind: "missing"|"different"|"unknown"}]},
            pins: [string], state_file: string, state_error?: string, window_error?: string, note?: string, notes?: [string]}"#,
    ),
    ("tooling_pin", "{pins: [string], item?: string, pinned?: boolean, changed?: boolean}"),
    (
        "tooling_setup_plan",
        r#"{platform: "ios"|"android", host?: {os: string, arch: string, abi: string},
            whpx?: {state: "enabled"|"restart_pending"|"feature_off"|"firmware_off", reason: string}|null,
            prompts?: integer, consent?: string, note?: string, detected?: {helpers: [{name: string, path: string|null, version: string|null, for: string, found: boolean}],
                xcodes: [object], xcode_select: string|null, homebrew_ask: boolean, can_sudo?: boolean|null},
            target?: {app: string, installed: boolean, why: string}|null,
            steps: [{id: string, what: string, command?: string, sudo?: boolean, installs?: [string], accepts?: string|null,
                elevated?: boolean, action?: object, download?: {url: string, file: string, requires_macos: string|null}}],
            licenses?: [{name: string, covers: string, license_id: string|null, step: string}],
            plan_token: string, notes: [string], blocked?: string, next?: string,
            scoped_to?: ["ios"|"tvos"|"watchos"|"visionos"], scoped_by?: "os"|"SIMEE_APPLE_OSES"}"#,
    ),
    (
        "tooling_xcode",
        r#"{pin: {dir: string, exists: boolean, simulator_kit: boolean, version: string|null}|null,
            in_use: {dir: string, source: string, reason: string}|{error: string}, state_file: string,
            installed: [{dir: string, version: string|null, simulator_kit: boolean}], changed?: boolean, note?: string}
            | {installed: [{dir: string, app: string|null, version: string|null, in_use: boolean, removable: boolean,
              blocked_by: [{why: string, reason: string}]}], source: string, limit: integer, origin?: string,
              available?: [{name: string, version: string, build: string, date: string|null, prerelease: boolean,
              requires_macos: string|null, download: string|null, installed: boolean}], available_error?: string, unreadable_pins?: [string]}
            | {removed: boolean, dry_run?: boolean, app: string, version: string|null, trashed_to?: string}
            | {prepare: "plan", app: string, version: string|null, build: string|null, why: string,
              license: {name: string, license_id: string|null, accepted: boolean|null, text: string}, first_launch_done: boolean|null,
              needs_root: boolean|null, can_sudo: boolean|null, steps: [object], script: string|null, accept_flag: "--accept-license", next: string}
            | {action: "install", status: "installed"|"already_installed", app: string, version: string,
              build?: string, xip?: string, xip_bytes?: integer, sha256?: string, pinned?: boolean, digest_file?: string,
              signature?: {status: string, chain: [string]}, backend_used?: "native"|"stock", release_checked?: boolean, fallback_reason?: string, leftover?: string,
              license_accepted: boolean|null, first_launch_done: boolean|null, needs_root: boolean|null, next: string,
              simee_pin?: string|null, pin_error?: string, url?: string, opened_browser?: boolean, note?: string, installed_by?: "xcodes"|"mas"}
            | {action: "install", status: "needs_download", version: string, reason: "no_browser"|"downloads_unreadable"|"expanded_app"|"downloading"|"waiting",
              url: string, file: string, folder: string, opened_browser: boolean, next: string}
            | {action: "install", status: "needs_sign_in"|"needs_terminal", version: string, command: string, next: string}"#,
    ),
    (
        "tooling_setup",
        r#"{platform: "ios"|"android", executed: boolean, plan_token: string,
            status?: "replanned"|"complete"|"needs_restart"|"needs_license"|"needs_admin"|"needs_download"|"declined"|"failed"|"cancelled", note?: string,
            results?: [{command?: string, what?: string, status: "done"|"already_done"|"needs_terminal"|"needs_sign_in"|"needs_restart"|"needs_license"|"needs_admin"|"needs_download"|"declined"|"failed"|"cancelled"|"not_run",
                id?: string, reason?: string, note?: string, exit?: string, output_tail?: string}],
            done?: integer, complete?: boolean, stopped?: string, log?: string,
            needs_admin?: {script: string|null, copy: string|null, read: string|null, run: string|null, xcode: string, license: {name: string, license_id: string|null}},
            needs_download?: {action: "install", status: "needs_download", version: string, reason: "no_browser"|"downloads_unreadable"|"expanded_app"|"downloading"|"waiting",
                url: string, file: string, folder: string, opened_browser: boolean, next: string},
            licenses_accepted?: [{name: string, license_id: string|null, xcode: string, version: string|null, build: string|null, accepted_at: integer}],
            detected?: object, target?: object|null, steps?: [object], licenses?: [object], notes?: [string], blocked?: string, next?: string,
            scoped_to?: ["ios"|"tvos"|"watchos"|"visionos"], scoped_by?: "os"|"SIMEE_APPLE_OSES"}"#,
    ),
    (
        "device_types",
        "[{identifier: string, name: string, model: string, product_family: string, screen_width: number, screen_height: number,
            screen_scale: number, platform: string, form_factor: string|null, families?: [string]}]",
    ),
    ("create", "{...@device_fields, admission?: @admission, backend_used?: string, fallback_reason?: string, device_picked?: string, system_image_picked?: string}"),
    ("delete", "{unlinked?: [string], teardown?: [object]}|null"),
    (
        "boot",
        "{device?: string, boot_s?: number, was_booted?: boolean, profile?: object, settled?: boolean, settle_s?: number,
            settle_error?: string, busiest?: [object], waited_s?: number, ...@load, admission?: @admission, pacing?: @pacing,
            lower_memory?: object, question?: object, project_file?: string}",
    ),
    (
        "boot_many",
        "{concurrency: integer, concurrency_why?: string, all_s: number, failed: integer, unsettled: integer, canceled?: boolean,
            devices: [{device: string, error?: string, boot_s?: number, started_s?: number, done_s?: number, console_port?: integer,
            serial?: string, settled?: boolean, settle_s?: number, settle_error?: string, busiest?: [@busy], parked?: @parked,
            park_error?: string}],
            parked?: integer, cloned?: [{device: string, name: string, clone_s: number}], warning?: string, admission?: @admission,
            pacing?: @pacing, lower_memory?: {on: boolean, why: string}, project_file?: string,
            question?: {parameter: string, text: string, running: [string], answers: [{lower_memory: string, text: string}]}}",
    ),
    (
        "golden_ensure",
        "{golden: @golden, built: boolean, settled_again?: boolean, build_s?: number, boot?: object, replaced?: {udid: string, runtime_build: string, why: string}}",
    ),
    ("golden_list", "[@golden]"),
    ("park", "{...@parked_fields, settle_check_s?: number}"),
    (
        "unpark",
        "{device: string, parked: boolean, continued?: integer, recovered?: integer, gone?: integer, skipped?: integer, cont_ms: number,
            parked_s: number|null, ready_ms: number|null, ready?: boolean, answer_ms?: number, ready_error?: string, stale_record?: boolean,
            frozen_ms?: integer|null, clock_stepped_ms?: integer, clock_error?: string, errors?: [string]}",
    ),
    ("admission_check", "@admission"),
    (
        "farm_status",
        r#"{ceiling: integer|null, limits: [{scope: string, used: integer, limit: integer, remaining: integer}], running: integer,
            devices: [@farm_device], queue: [{position: integer, pid: integer, method: string,
            subject: string, devices: [string], state: "waiting"|"booting", waited_s: number, booting_s?: number}],
            headroom: [{platform: string, form_factor: string, admissible: integer, booted: integer|null, held: integer|null,
            reusable: integer|null, verdict: "admit"|"hold"|"backoff",
            reasons: [string]}], dir: string|null, recordings: {dir: string, recordings: integer, bytes: integer,
            kept_bytes: integer, quota: integer, backlog: {recordings: integer, bytes: integer, ceiling: integer}}|null,
            sleep_hold: {setting: "auto"|"never", held: boolean, since?: integer, pid?: integer, error?: string}|null}"#,
    ),
    (
        "ready",
        "{ready: boolean, reasons: [string],
            capacity: {ios: {free: integer|null, max: integer|null}, android: {free: integer|null, max: integer|null}}}",
    ),
    ("farm_ceiling", "{ceiling: integer|null, android: integer|null, ios: integer|null, android_vcpus: integer|null, android_boots: integer|null, ios_boots: integer|null, by_form_factor: {*: integer}, sleep_hold: string}"),
    (
        "device_lease",
        "{device: string, action: string, held?: boolean, holder?: {owner: string, expires_in_s: integer, persist: boolean}|null,
            previous?: {owner: string, expires_in_s: integer, persist: boolean}|null, released?: boolean, observers?: integer, observing?: boolean,
            restored?: [{device: string, restored: [string], unfollowed: boolean, error?: string, diverged?: integer}],
            quiet?: boolean, waited_ms?: integer, last_action_ms_ago?: integer|null}",
    ),
    (
        "journal",
        "{device: string, holder: string|null, count: integer, dirty: boolean, journaled: [string], not_journaled: [string], entries: [{seq: integer, owner: string, kind: string, key: string, method: string, backend_used: string|null, state: string, prior: object, applied: object}]}",
    ),
    (
        "journal_revert",
        "{device: string, reverted: integer, steps: [{seq: integer, kind: string, key: string, outcome: \"reverted\"|\"diverged\"|\"revert_failed\", backend_used: string|null, error?: string}]}",
    ),
    ("scene_get", "@scene"),
    ("scene_set", "{...@scene_fields, fold?: object, fold_error?: string}"),
    (
        "scene_describe",
        r#"{device: string|null, platform: "ios"|"android", scene_revision: integer,
            body: {id: string, name: string, source: "published"|"generic", note: string, size_mm: [number], foldable: boolean,
                hinge_range: [number]|null},
            finish: {choice: string, frame: string, frame_color: string, back: string, back_color: string, note?: string},
            environment: object|null,
            camera: {yaw: number, pitch: number, zoom: number, pan_x: number, pan_y: number, one_to_one: number, lens_mm: number, focus: string|number|object, f_number: number|null},
            turn: {flip: boolean, spin: number},
            placement: {display: "main"|"inner"|"outer", face: "front"|"back", quarters: number, hinge: number},
            screens: [{display: "main"|"inner"|"outer", face: "front"|"back", px: [number], ppi: number, size_mm: [number],
                rect_mm: [number], center_mm: [number], diagonal_in: number, live: boolean}],
            slot: {width: number, height: number},
            projection: {fovy_deg: number, focus_mm: number, pupil_mm: number, eye_mm: [number], target_mm: [number], from_behind: boolean, view_proj: [number],
                flat_screen: [number], screen_corners: [[number]]|null}}"#,
    ),
    (
        "scene_render",
        "{width: number, height: number, png?: string, path?: string, device: string|null, body: string, frame: boolean, frame_error?: string, renderer: string, renderer_note?: string, handed_off?: string, scene_revision: integer, progress?: number, source?: \"recording\", warnings?: [string]}",
    ),
    (
        "scene_play",
        r#"{state?: "planned"|"finished"|"stopped", name?: string, steps?: integer, calls?: integer, played?: integer, total_ms?: integer,
            devices?: [string], timeline?: [{at_ms: integer, step: integer, set: object}], running?: boolean, done?: integer,
            stopping?: boolean, stopped?: boolean}"#,
    ),
    (
        "scene_record",
        r#"{state?: "planned"|"finished"|"stopped", device?: string, name?: string, steps?: integer, frames?: integer, rendered?: integer,
            fps?: number, width?: number, height?: number, duration_ms?: integer, renderer?: "software"|"gpu", renderer_note?: string, handed_off?: string, source?: "synthetic"|"live"|"recording",
            path?: string, bytes?: integer, frames_dir?: string, encoder?: boolean, warnings?: [string], running?: boolean, done?: integer,
            stopping?: boolean, stopped?: boolean}"#,
    ),
    ("scene_locate", "@scene_point"),
    ("scene_tap", "@scene_point"),
    ("settle", "{settle_s: number, ...@load, ...@ui_ready}"),
    ("profile", "{applied?: {*: boolean|null}, name?: string, failed?: [string], disabled?: integer, already?: integer, not_loaded?: [string], enabled?: integer, posters_stopped?: integer}"),
    (
        "clone",
        "{...@device_fields, admission?: @admission, backend_used?: string, fallback_reason?: string, relocated?: {files: integer, links: integer, checkpointed: integer, verified: integer,
            relocate_s: number, checkpoint_failed?: [string], reindexed?: [string]}}",
    ),
    (
        "export",
        "{device: string, to: string, summary: object, identity: object, captures: {disks: boolean, ram: boolean}, resume: string,
            secrets: [object], guest_identity: object, dropped: [string], left_out?: [string], links: [@link_hint]}",
    ),
    (
        "import",
        "{device: @device, system_image?: string, mismatch?: string|null, runtime?: {identifier: string, name: string,
            version: string, build: string}, dropped: [string], extracted: object, exported_as: string, guest_identity?: object,
            note?: string, notes?: [string], resume?: string, relink_hints: [@link_hint]}",
    ),
    (
        "app_export",
        "{device: string, bundle_id: string, to: string, version?: string|null, build?: string|null, access: string,
            parts: [{kind: string, path: string, layout: string, name?: string, files: integer, bytes: integer}], summary: object,
            identity: object, secrets: [object], dropped: [string], left_out?: [string]}",
    ),
    (
        "app_import",
        "{device: string, bundle_id: string, from: string, applied: [string], skipped: [string], installed: boolean, uid?: integer,
            exported_from: string, version?: string|null, build?: string|null}",
    ),
    (
        "relocate",
        "{device: string, from: string, to: string, files: integer, bytes: integer, needs_bytes: integer, free_bytes?: integer, clones: boolean,
            keeps_holes: boolean, resumes: boolean, plan_token: string, dry_run: boolean, executed: boolean, blocked?: string, next?: string,
            copied?: \"reflink\"|\"sparse copy\"|\"copy\", note?: string, udid?: string, previous_udid?: string,
            relocated?: {files: integer, links: integer, checkpointed: integer, verified: integer, relocate_s: number, checkpoint_failed?: [string], reindexed?: [string]},
            repathed?: {files: integer, links: integer, dropped: integer, left: [string]}, backend_used?: string, fallback_reason?: string}",
    ),
    ("rename", "{device: string, name: string, previous: string, note?: string}"),
    ("shutdown_all", "{devices: [{udid: string, name: string, platform: \"android\"|\"ios\", state: \"stopped\"|\"left\"|\"stopping\"|\"failed\", ms?: integer, synced?: boolean, sync_error?: string, reason?: string, writing?: boolean, error?: string}], stopped: integer, left: integer, stopping: integer, failed: integer, within_s: integer, ok: boolean}"),
    ("shutdown", "null | {already?: boolean, synced?: boolean, sync_error?: string, swept?: integer, killed?: integer, backend_used?: string, fallback_reason?: string}"),
    ("erase", "null"),
    (
        "reset",
        "{action: string, device: string, clean?: boolean, uninstalled?: [string], cleared?: [string], missing?: [string], files_removed?: [string]|null, files?: integer|null, files_error?: string, files_ms?: integer,
            settings_put?: integer, settings_deleted?: integer, ignored?: [string], kept?: [string], kept_rows?: [string], failed?: [{step: string, target: string, error: string}],
            read_ms?: integer, apps_ms?: integer, settings_ms?: integer, reset_ms?: integer, settings_path?: string, apps?: integer,
            settings_rows?: integer, record?: string, capture_ms?: integer, captured_unix?: integer, at_baseline?: boolean,
            plan?: object, forgot?: boolean, default_action?: boolean, apply_with?: string}",
    ),
    (
        "device_snapshot",
        "{action: string, device: string, name?: string, kind?: string, os?: string, time_ms?: integer, foreground?: string|null,
            apps?: [string], settings_rows?: integer, bytes?: integer, dir?: string, failed?: [object], capture_ms?: integer, settings_path?: string,
            count?: integer, total_bytes?: integer, snapshots?: [{name: string, kind?: string, os?: string, time_ms?: integer,
            foreground?: string|null, apps?: [string], settings_rows?: integer, bytes: integer, error?: string}], deleted?: boolean, clean?: boolean,
            settings_put?: integer, settings_deleted?: integer, added?: [string], missing?: [string], ignored?: [string],
            kept_rows?: [string], restore_ms?: integer}",
    ),
    ("link", "{link: @link}"),
    ("unlink", "{unlinked: [string], teardown: [{id: string, watch?: string, shut_down?: boolean, error?: string}]}"),
    ("links", "[@link]"),
    ("link_status", "{link: @link, checks: [{name: string, ok: boolean, detail: string}]}"),
    (
        "perf_series",
        r#"{device: string, from: integer, to: integer, series: [{metric: string, unit: string|null, tier: "raw"|"mid"|"long",
            step_ms: integer, raw: boolean, points: [{t: integer, min: number, max: number, mean: number, p95: number,
            count: integer}]}], records: [@perf_record], note?: string}"#,
    ),
    (
        "perf_watch",
        "{device: string, cursor: string, samples: [{t: integer, values: object}], more?: boolean, missed_possible?: boolean, note?: string}",
    ),
    (
        "perf_metrics",
        r#"{root: string, devices: [{device: string, records: integer, metrics: [{metric: string, unit: string|null,
            tiers: [{tier: "raw"|"mid"|"long", from: integer, to: integer, points: integer}]}]}], retention: @perf_retention, note?: string}"#,
    ),
    ("perf_records", "{records: [@perf_record], note?: string}"),
    ("perf_record", "@perf_record"),
    ("perf_record_open", "{id: string, artifact: string, open_with: string|null, commands: [[string]], note: string|null}"),
    ("perf_record_delete", "{deleted: string, bytes: integer}"),
    (
        "perf_record_query",
        "{id: string, query: \"top\"|\"tree\"|\"hangs\"|\"window\"|\"frames\", device: string, source?: \"perfetto\"|\"xctrace\", basis?: string, \
         unit?: \"samples\"|\"nanos\", total_weight?: integer, samples?: integer, functions?: [{function: string, self_weight: integer, self_pct: number, \
         total_weight: integer, total_pct: number, self_ms?: number}], roots?: [object], hangs?: any, top?: [object], omitted?: integer, \
         frames?: integer, late?: integer, late_reasons?: [{reason: string, frames: integer}], worst?: [object], frame_timeline?: object, gc?: object, \
         truncated?: {events: integer, note?: string}, unavailable?: string}",
    ),
    ("perf_record_compare", "{id: string, other: string, query: \"compare\", device: string, a: object, b: object, changes: [{function: string, a_pct: number, b_pct: number, delta_pct: number, a_ms?: number, b_ms?: number}], omitted: integer, truncated?: object}"),
    // #686: the memory tools' kept dumps and reports.
    ("mem_artifacts", "{artifacts: [@mem_artifact], total_bytes: integer, budget_bytes: integer}"),
    ("mem_artifact", "{...@mem_artifact_fields, size?: integer, truncated?: boolean, text?: string, base64?: string, note?: string}"),
    ("mem_artifact_delete", "{deleted: string, bytes: integer}"),
    (
        "perf_retention",
        "{root: string, retention: @perf_retention, changed: boolean, pruned?: {segments: integer, segment_bytes: integer, records: integer, record_bytes: integer}}",
    ),
    // #670: a check's report, a saved baseline, and the list of them.
    (
        "perf_check",
        r#"{verdict: "pass"|"fail"|"not_evaluated", passed: boolean, fail_on: "error"|"warning"|"never",
            counts: {pass: integer, warn: integer, fail: integer, not_evaluated: integer},
            results: [{rule: string, metric: string, stat: string, op: "<="|"<"|">="|">", severity: "warning"|"error",
                unit: string|null, value: number|null, limit: number|null, baseline: number|null, delta: number|null,
                delta_pct: number|null, noise: number|null, score: number|null, samples: integer, exact: boolean,
                verdict: "pass"|"warn"|"fail"|"not_evaluated", reason: string|null}],
            device: string, app: string|null, platform: "ios"|"android", form_factor: string|null, from: integer, to: integer,
            baseline: object|null, host_load: number|null, host_load_source: "window"|"now", max_host_load: number,
            host_loaded: boolean, notes: [string], record: object|null,
            record_error?: string}"#,
    ),
    (
        "perf_baseline",
        r#"{name: string, device: string, app?: string, from: integer, to: integer, created: integer, updated: integer,
            expires: integer, expired: boolean, runs: integer, weight: number, host_load: number|null,
            metrics: {*: {unit?: string, samples: integer, exact?: boolean, stats: {*: number}, spread: {*: number}}}, merged?: boolean,
            replaced?: boolean, notes?: [string]}"#,
    ),
    (
        "perf_baselines",
        r#"{baselines: [{name: string, device: string, app: string|null, from: integer, to: integer, created: integer, updated: integer,
            expires: integer, expired: boolean, runs: integer, metrics: [string]}]} | {name: string, device: string, metrics: object}"#,
    ),
    (
        "trace_start",
        r#"{trace_id: string, device: string, platform: "ios"|"android", app: string|null, state: string, started_ms: integer|null,
            max_s: number, buffer_mb?: integer, template?: string, categories?: [string], backend_used: string, fallback_reason?: string}"#,
    ),
    ("trace_stop", "@perf_record"),
    ("trace", "{...@perf_record_fields, backend_used?: string, fallback_reason?: string}"),
    (
        "traces",
        r#"{traces: [{trace_id: string, device: string, platform: "ios"|"android", app: string|null, state: string,
            started_ms: integer|null, max_s: number, buffer_mb?: integer, template?: string, categories?: [string], backend_used: string}]}"#,
    ),
    ("screen", "{width: number, height: number}"),
    (
        "safe_area",
        r#"{platform: string, source: "os"|"measured"|"model", width: number, height: number, rotation: number, scale: number|null,
            insets: {top: number, left: number, bottom: number, right: number}, insets_pt?: object, insets_dp?: object,
            cutouts: [{left: number, top: number, width: number, height: number}], cutouts_pt?: [object], cutouts_dp?: [object],
            cutout_path?: {spec: string, bounds: object|null}, measured_on?: [string], note?: string}"#,
    ),
    (
        "screenshot",
        "{width: number, height: number, captured_ns?: integer, png?: string, jpeg?: string, hash?: string, path?: string, format?: string, image_width?: number, image_height?: number, crop?: {requested: object, shown: object, clipped: boolean, pixels: object, screen: {width: number, height: number}, scale: number, element?: object}, backend_used?: string, fallback_reason?: string}",
    ),
    (
        "thumbnail",
        "{device: string, platform: string, refreshed: boolean, running: boolean, captured_ms: integer|null, label: string, age_ms?: integer, width?: number, \
         height?: number, png?: string, path?: string, refresh_error?: string}",
    ),
    (
        "wait_idle",
        r#"{waited_ms: integer, frames?: integer, first_frame_ms?: integer|null, ignored?: [string], width?: number, height?: number, png?: string, path?: string,
            backend_used?: "native"|"stock", fallback_reason?: string, bundle_id?: string, polls?: integer, criterion?: string}"#,
    ),
    (
        "frames",
        "{device: string, platform: string, source: string, fps: number, frames: integer, window_s: number, interval_p50_ms: number|null, \
            interval_p95_ms: number|null, interval_p99_ms: number|null, long: integer, jank: string, idle_s: number, idle: boolean, \
            vsync_hz: number, total: integer, since_s: number}",
    ),
    (
        "signposts",
        "{device: string, platform: string, on: boolean, via?: string, filters?: object, predicate?: string, started_ms?: integer, duration_ms?: integer, lines?: integer, \
            signposts?: integer, intervals?: integer, listed?: [object], kinds?: [object], open?: integer|[object], unpaired_ends?: integer, events?: integer, dropped?: object, \
            long_lines?: integer, series?: {written: integer, refused: integer, error: string|null}, stream_ended?: boolean, record?: string|null, trace_file?: string|null, \
            limits?: [string], backend_used?: string, fallback_reason?: string}",
    ),
    (
        "frame_stats",
        "{device: string, platform: string, source: string, reset: boolean, age_ms: integer, package: string, total_frames: integer, janky_frames: integer, \
            janky_pct: number|null, p50_ms: number|null, p90_ms: number|null, p95_ms: number|null, p99_ms: number|null, missed_vsync: integer, \
            high_input_latency: integer, slow_ui_thread: integer, slow_bitmap_uploads: integer, slow_draw_commands: integer, \
            deadline_missed: integer, fps_moving: number|null, moving_s: number, idle_gaps: integer, refresh_hz: number|null}",
    ),
    (
        "stream_start",
        "{stream_id: string, whip_resource: string, whep_url?: string, lease_ttl_s: integer, device: string, display?: string, shared: boolean, reason?: string,
            fps: number, max_size: number|null, bitrate: integer, bitrate_note?: string, screen_note?: string, input?: boolean, input_note?: string}",
    ),
    ("stream_status", "{...@stream}"),
    ("stream_stop", "{...@stream, deleted: boolean, delete_error?: string}"),
    ("streams", "[{...@stream}]"),
    (
        "record_start",
        "{id: string, lease_token: string, state: string, shared_encoder: boolean, device: string, lease_s: integer|null, max_duration_s: integer|null, fps: number, max_size: number|null, bitrate?: integer, bitrate_note?: string, dir: string, display?: string, reason?: string, screen_note?: string, hold?: @hold}",
    ),
    ("record_stop", "object"),
    ("record_status", "{...@take} | {ring: string|object, takes: [{...@take}]}"),
    ("record_mark", "{t_ns: integer|null, marked?: [{id: string, t_ns: integer}], ring_t_ns?: integer}"),
    (
        "record_track_append",
        "{id: string, track: string, written: integer, moved: integer, redacted_fields: integer, count: integer, bytes: integer, repeated: boolean, warning?: string}",
    ),
    (
        "record_ring",
        "{armed: boolean, device: string, seconds?: integer, bytes?: integer, logs?: boolean, fill?: integer, held_ns?: integer, segments?: integer, evicted?: integer, saves?: integer, markers?: integer, owner?: integer, video?: @video, note?: string, error?: string}",
    ),
    (
        "record_save",
        "{id: string, device: string, dir: string, origin: object, keep: boolean, span: {t0_ns: integer, t1_ns: integer}, segments: integer, bytes: integer, tfdt_base_ns: integer, markers: integer}",
    ),
    ("recordings", "{recordings: [@recording_summary], next_cursor: string|null}"),
    ("recording", "object"),
    (
        "recording_events",
        "{id: string, track: \"events\"|\"logs\"|\"network\"|\"perf\"|\"signposts\"|\"client\", source?: string, rows: [object], next_cursor: string|null, redacted: boolean, warnings?: [string]}",
    ),
    (
        "recording_frame",
        "{width: number, height: number, png?: string, jpeg?: string, path?: string, format?: string, image_width?: number, image_height?: number, t_ns: integer, requested_t_ns: integer, source: \"segments\"|\"webm\", display?: string}",
    ),
    (
        "recording_motion",
        r#"{same: boolean, steps: [{step: integer, what: "tap"|"long_press"|"swipe",
            before?: {first_moved_ms: integer|null, off_finger_pt: number, at_lift_pt: number, moved_pt: number, settled_ms: integer},
            after?: {first_moved_ms: integer|null, off_finger_pt: number, at_lift_pt: number, moved_pt: number, settled_ms: integer},
            before_began_ms?: integer, after_began_ms?: integer,
            divergence?: {top_pt: number, bottom_pt: number, from_ms: integer, worst_ms: integer, before_pt: number, after_pt: number, before: [[number]], after: [[number]]}}],
            tolerance: {points: number, ms: integer}, rows: integer, diverged_step?: integer, frames?: {before_t_ns: integer, after_t_ns: integer}}"#,
    ),
    (
        "recording_attach",
        "{id: string, attached: {name: string, path: string, kind: string, t0_ns: integer, t1_ns: integer, record_id?: string, source?: string}, attachment_count: integer}",
    ),
    (
        "recording_track_import",
        "{id: string, track: string, written: integer, moved: integer, skipped: integer, ambiguous: integer, jumped: integer, redacted_fields: integer, count: integer, bytes: integer, replaced: boolean, unchanged: boolean}",
    ),
    (
        "recording_export",
        "{id: string, format: \"har\"|\"perfetto\"|\"automobile_plan\"|\"webm\"|\"mp4\"|\"bundle\", path: string, bytes: integer, redacted: boolean, warnings: [string], start_ns?: integer, duration_ns?: integer, copied?: boolean, audio?: boolean, entries?: integer, clipped?: integer, skipped?: integer, rows?: {events: integer, logs: integer, flows: integer, samples: integer, signposts: integer, client: integer}}",
    ),
    (
        "recording_files",
        r#"{id: string, state: "recording"|"finalizing"|"complete"|"partial", cursor: integer, final: boolean, files: [{path: string,
            kind: "manifest"|"video"|"track"|"index"|"log"|"audio"|"attachment", bytes: integer, version: integer,
            promise: "sealed"|"growing"|"provisional", sha256?: string}], superseded: [{path: string, by: string|null}], unreadable: [string],
            skipped: [string], more?: boolean, reset?: boolean, seal_error?: string, ...@holding}"#,
    ),
    ("recording_hold", "{id: string, hold: string, label: string|null, ttl_s: integer, until_unix_ms: integer|null}"),
    ("recording_release", "{id: string, hold: string, released: boolean, expired_unix_ms?: integer}"),
    ("recording_delete", "{deleted: string}"),
    (
        "contrast_check",
        r#"{failing: integer, scale: number, scale_source: "param"|"device"|"assumed", width?: number, height?: number, png?: string,
            path?: string, checked?: integer, findings?: [@finding], appearances?: {*: object}, restored?: "light"|"dark"}"#,
    ),
    (
        "a11y_tree",
        "{source: \"axserver\"|\"ax\"|\"uiautomator\"|\"uiautomation\", read_ms: integer, nodes: integer, total: integer, truncated: integer, scale?: number, tree?: object, elements?: [object]}",
    ),
    (
        "a11y_element",
        "{source: \"axserver\"|\"ax\"|\"uiautomator\"|\"uiautomation\", read_ms: integer, x: number, y: number, element: object|null, ancestors: [object], center?: {x: number, y: number}}",
    ),
    (
        "a11y_audit",
        r#"{source: string, passed: boolean, level: "aa"|"aaa", region?: {x: number, y: number, width: number, height: number}, fail_on: "error"|"warning"|"never", findings: [@audit_finding], summary: {*: integer}, truncated?: {total: integer, omitted: integer, omitted_by_rule: {*: integer}}, not_evaluated: [{rule: string, reason: string}], scale?: number, baseline?: {name: string, mode: "record"|"compare"}, baseline_diff?: {new: [object], fixed: [object], unchanged: integer}, backend_used?: string, fallback_reason?: string}"#,
    ),
    ("tap", r#"null|{backend_used?: string, fallback_reason?: string, screen_reader?: object, target?: object, checked?: boolean, skipped?: "already-checked", after_launch?: object}"#),
    ("swipe", r#"null|{backend_used?: string, fallback_reason?: string, target?: object, found?: boolean, swipes?: integer, moved_swipes?: integer, reached_end?: boolean, elapsed_ms?: integer, element?: object}"#),
    ("scroll", "{strokes?: integer, via?: string, target?: object, found?: boolean, swipes?: integer, moved_swipes?: integer, reached_end?: boolean, elapsed_ms?: integer, element?: object}"),
    ("pinch", "{distance_start: number, distance_end: number, scale: number, rotation_degrees: number, system_alerts?: object}"),
    ("multi_touch", "{fingers: integer, finger_spacing: number, warning?: string, system_alerts?: object}"),
    ("drag_path", "null|{system_alerts?: object}"),
    ("drag_and_drop", "{hold_ms: integer, duration_ms: integer, release_hold_ms: integer, distance: number, target?: object, system_alerts?: object}"),
    ("touch", "null"),
    ("button", r#"null|{backend_used: string, fallback_reason?: string}"#),
    (
        "type",
        r#"null|{hardware_keyboard?: string, clipboard_restored?: boolean, settle_ms?: integer, note?: string, not_restored?: [string], reason?: string,
            warning?: string, mode?: "ime"|"ime_keys", keyboard_profile?: string, inserted?: string, backend_used?: string, fallback_reason?: string}"#,
    ),
    // Android's android_keycode (#2437): the keys pressed in order and the path that ran.
    (
        "key",
        r#"null|{keys: [string], keycodes: [integer], long_press: boolean, hold_ms?: integer, backend_used: "native"|"stock",
            fallback_reason?: string}"#,
    ),
    (
        "repair_input",
        r#"{before: {dtuhidd_active: boolean|null, path: "legacy"|"dtuhidd"|"unknown"},
            after: {dtuhidd_active: boolean|null, path: "legacy"|"dtuhidd"|"unknown"}, elapsed_ms: integer}"#,
    ),
    // iOS (#3052): {url, route, app: the app in front once `route: app`'s app is (null for auto, #3135),
    // links?: app_links' answer when route app set them}; Android (#3135): {url, app: the resumed
    // activity's package after the open, or null}. Kept as `object`: open_url is a core tool, within the core
    // tools/list's size budget.
    ("open_url", "null | object"),
    // Android (#2441): what was installed (an app's files, or the package another user's copy was installed from) and the path.
    (
        "install",
        "null|object",
    ),
    (
        "apk_check",
        r#"{verdict: "will_fail"|"may_fail"|"nothing_found",
            findings: [{code: string, severity: "will_fail"|"may_fail", file: string, message: string, libraries?: [string]}],
            not_checked: [{check: "abis"|"page_size"|"splits"|"api_level"|"signature"|"version_name", file?: string, reason: string}],
            files: [string], package: string|null, version_code: integer|null, version_name: string|null,
            device: null|{api: integer|null, abis: [string], page_size: integer|null, installed: boolean|null}}"#,
    ),
    ("uninstall", "null | {already?: boolean, data_kept?: boolean, unparked?: boolean, warning?: string, backend_used?: string, fallback_reason?: string}"),
    ("launch", "{pid: integer|null, activity?: string, backend_used?: string, fallback_reason?: string}"),
    ("terminate", "null | {already?: boolean, unparked?: boolean, warning?: string, backend_used?: string, fallback_reason?: string}"),
    (
        "app_state",
        r#"{bundle_id: string, state: "foreground"|"background"|"suspended"|"terminated", running: boolean, pid: integer|null,
            suspended: boolean|null, backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "wait_for_app_state",
        r#"{bundle_id: string, state: "foreground"|"background"|"suspended"|"terminated", running: boolean, pid: integer|null,
            suspended: boolean|null, matched: boolean, waited_ms: integer, backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "background_app",
        r#"{bundle_id: string, state: "foreground"|"background"|"suspended"|"terminated", running: boolean, pid: integer|null,
            suspended: boolean|null, was: string, pressed_home: boolean, killed: boolean, waited_ms: integer, note?: string,
            backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "crash_app",
        r#"{bundle_id: string, pid: integer, signal: string, crashed: boolean, state: string, report: string|null, waited_ms: integer,
            note?: string, backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "startup_time",
        "{kind: string, method: string, runs: integer, median_ms: number, p90_ms: number, min_ms: number, max_ms: number, samples_ms: [number], discarded?: [string], activity?: string, compiled?: string, \
         fully_drawn?: {median_ms: number|null, p90_ms: number|null, samples_ms: [integer|null], missing: integer}, os_transition_median_ms?: number}",
    ),
    (
        "wear",
        r#"{ambient: {requested: "on"|"off"|null, wakefulness: string|null, reached: boolean|null},
            surface?: {command?: string, result?: integer, index?: integer, shown?: boolean, applied?: boolean|null, providers?: [string],
                active?: {package: string, favorite_id: integer|null, fallback: boolean},
                favorites?: [{favorite_id: integer, package: string, slots: [{slot: integer, type: number, provider: string|null}]}]}, backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    ("apps", "[string]|{apps: [object], installed: integer, backend_used: string}"),
    (
        "users",
        r#"{count: integer, current: integer|null, users: [{id: integer, name: string, kind: "full"|"guest"|"profile"|"restricted"|"demo"|"system",
            flags: integer, flag_names: [string], running: boolean, current: boolean}], backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "setprop",
        r#"{key: string, value: string, prior: string|null, commands: [string], backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "getprop",
        r#"{count: integer, properties: {*: string|null}, missing?: [string], backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "tasks",
        r#"{count: integer, resumed_task: integer|null, backend_used: "native"|"stock", fallback_reason?: string,
            tasks: [{id: integer, user: integer|null, package: string|null, affinity: string|null, root_activity: string|null,
            top_activity: string|null, mode: string|null, bounds: {left: number, top: number, right: number, bottom: number}|null,
            resumed: boolean, activities: [{component: string, index: integer}]}]}"#,
    ),
    (
        "window_mode",
        r#"{task: integer, package: string|null, mode: "fullscreen"|"freeform"|"pip"|"split", previous_mode: string|null,
            windowing_mode: string|null, bounds: {left: number, top: number, right: number, bottom: number}|null, changed: boolean,
            attempts: [{command: string, outcome: "ok"|"failed"|"not_reached", detail?: string}], method?: string,
            settings_before?: {*: string|null}, restore?: [{action: "put"|"delete", namespace: "global", key: string, value?: string}], backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "app_info",
        r#"{platform: "android"|"ios", bundle_id: string, version: string|null, build: string|null, debuggable: boolean, hidden?: boolean|null, suspended?: boolean|null,
            install_time: string|null, deep_links: [string], backend_used: "native"|"stock", fallback_reason?: string,
            min_sdk?: integer|null, target_sdk?: integer|null, update_time?: string|null, apk?: string|null,
            launcher_activities?: [string], intent_filters?: [{activity: string, actions: [string], categories: [string],
            schemes: [string], authorities: [string], paths: [string], mime_types: [string], auto_verify: boolean}],
            name?: string|null, executable?: string|null, minimum_os?: string|null, sdk?: string|null, entitlements?: object,
            url_schemes?: [string], associated_domains?: [string],
            signing: {scheme?: string|null, certificates?: [{sha256: string}], kind?: "adhoc"|"certificate"|"unsigned",
            identifier?: string|null, team_id?: string|null, cdhash?: string|null}}"#,
    ),
    (
        "appearance",
        "null | {mode: string, following?: boolean, backend_used?: \"native\"|\"stock\", fallback_reason?: string}",
    ),
    (
        "device_resources",
        r#"{resources: {*: {state: "on"|"off"|"mixed"|"missing", about: string, parts: {*: string}}}, changed: [string],
            backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "screen_awake",
        "{on: boolean, stay_on_while_plugged_in?: number, screen_timeout_ms?: integer|null, commands?: [string], \
         prior?: object|null, restored?: [string], changed?: boolean, note?: string, backend_used?: \"native\"|\"stock\", \
         fallback_reason?: string}",
    ),
    ("location", "null"),
    (
        "location_route",
        r#"{device: string, platform: "android"|"ios", state: "playing"|"paused"|"finished"|"stopped"|"failed"|"idle", loop?: boolean,
            elapsed_s?: number, duration_s?: number, progress?: number, lap?: integer, points?: integer, leg?: integer,
            distance_m?: number, total_distance_m?: number, updates?: integer, interval_ms?: integer,
            fix?: {latitude: number, longitude: number, altitude: number|null, speed_mps: number, bearing_deg: number}, error?: string}"#,
    ),
    (
        "privacy",
        "{bundle_id: string, service: string, action: \"grant\"|\"revoke\"|\"deny\"|\"reset\"|\"read\", granted: boolean, \
         states: {*: {state: \"granted\"|\"denied\"|\"limited\"|\"provisional\"|\"ephemeral\"|\"not_determined\"|null, service?: string, auth_value?: integer|null, \
         authorization?: integer|null, granted?: boolean|null, flags?: [string], settings?: {alert: boolean|null, badge: boolean|null, \
         sound: boolean|null, lock_screen: boolean|null, notification_center: boolean|null, style: \"none\"|\"banner\"|\"alert\"}|null, \
         error?: string}}, target_sdk?: integer|null, \
         permissions?: {*: boolean|null}, app_ops?: {*: string|null}, commands?: [string], installed?: boolean, \
         backend_used: \"native\"|\"stock\", fallback_reason?: string}",
    ),
    ("push", "null"),
    (
        "push_readiness",
        r#"{platform: "android"|"ios", bundle_id: string, ready: boolean, failing: [string], unknown: [string], checks: [{name: string, ok: boolean|null, value: any, hint: string|null}], backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    // The fields the call set, as given, and the path that set them.
    (
        "status_bar",
        "null | {backend_used: \"native\"|\"stock\", fallback_reason?: string} | {overridden: boolean, overrides: object|null, \
         backend_used?: \"native\"|\"stock\", fallback_reason?: string}",
    ),
    ("clear_status_bar", "null"),
    (
        "content_size",
        "null | {size: string|null, font_scale?: number|null, commands?: [string], shared_scale_with?: [string], backend_used?: \"native\"|\"stock\", fallback_reason?: string}",
    ),
    (
        "display_density",
        "{dpi: integer|null, physical_dpi: integer|null, override_dpi: integer|null, resolution: string|null, \
         physical_resolution: string|null, override_resolution: string|null, commands: [string]}",
    ),
    (
        "settings",
        r#"{namespace: "system"|"secure"|"global", user?: integer|"current", key?: string, value?: string|null, deleted?: boolean|null,
            count?: integer, settings?: {*: string|null}}"#,
    ),
    (
        "connectivity",
        r#"{wifi: boolean|null, data: boolean|null, bluetooth: boolean|null, nfc: boolean|null, airplane: boolean|null,
            location: boolean|null, commands: [string], backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "media_session",
        r#"{sessions: [{package: string, tag: string, user_id: integer, active: boolean, state: string, position_ms?: integer,
            speed?: number, actions?: [string], metadata?: object, is_media_button_session: boolean}],
            media_button_session: object|null, matched?: boolean, waited_ms?: integer, key?: string, handled_by?: object|null,
            previous_state?: string, state?: string, state_changed?: boolean, restore?: string,
            backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "jobs",
        r#"{package: string|null, backend_used: "native"|"stock", fallback_reason?: string, count?: integer,
            jobs?: [{job_id: integer, namespace?: string, user_id: integer, package: string, service: string, work_manager: boolean, worker_class?: string,
            periodic: boolean, interval_ms?: integer, flex_ms?: integer, required_constraints: [string],
            unsatisfied_constraints: [string], network_type?: string, earliest_run_in_ms?: integer,
            latest_run_in_ms?: integer, pending: boolean, running: boolean}],
            workers?: [{work_id: string, worker: string, job_id?: integer, state: string, unique_name?: string, tags: [string]}],
            ran?: boolean, job_id?: integer, namespace?: string, forced?: boolean, output?: string,
            worker?: {work_id: string, worker: string, job_id?: integer, state: string, unique_name?: string, tags: [string]}}"#,
    ),
    (
        "alarms",
        r#"{package: string|null, count: integer, alarms: [{package: string, alarm_type: string, wakeup: boolean, tag?: string,
            trigger_in_ms?: integer, window_ms?: integer, repeat_interval_ms?: integer, flags?: integer, operation?: string}],
            backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "display_profile",
        r#"{cutout: string|null, nav_mode: string|null, force_dark: boolean|null, oem?: string,
            previous: {cutout: string|null, nav_mode: string|null},
            available: {cutout: [string]|null, nav_mode: [string]|null}, commands: [string], backend_used: "native"|"stock",
            fallback_reason?: string}"#,
    ),
    (
        "screen_lock",
        r#"{lock: "pin"|"password"|"pattern"|"none", commands: [string], backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "keystore",
        r#"{bundle_id?: string, aliases?: [string], deleted?: [string], certificates?: [string],
            attestation?: {attestation_version: integer, attestation_security_level: string, keymaster_version: integer,
            keymaster_security_level: string, challenge: string,
            app: {packages: [{name: string, version: integer}], signature_digests: [string]}|null,
            root_of_trust: {verified_boot_key: string, device_locked: boolean, verified_boot_state: string,
            verified_boot_hash: string|null}|null, chain: [{subject: string, issuer: string}]},
            backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "haptics",
        r#"{recording: boolean, since?: string, count?: integer, collapsed?: integer, unparsed?: integer, unparsed_lines?: [string], events: [{at_ms: integer, time: string,
            kind: "oneshot"|"waveform"|"predefined"|"composed"|"other", source: "vibrator_service", duration_ms: integer|null,
            amplitude: number|null, effect?: string, pattern?: [{duration_ms: integer, amplitude: number|null}], repeat?: integer,
            played_ms?: integer, status?: string, usage?: string, package?: string, uid?: integer, reason?: string, collapsed_before?: integer}],
            source: string, limits: [string], backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "manufacturer_profile",
        r#"{action: "list"|"describe"|"apply"|"reset", profiles?: [object], profile?: object, applied?: string|null, oem?: string,
            status?: "applied"|"partial", steps?: [{facet: "keyboard"|"kill"|"display", status: "applied"|"failed", value?: string|object|null, detail?: string}],
            replaced?: string|null}"#,
    ),
    (
        "keyboard_profiles",
        r#"{active: string|null, previous?: string|null, profiles: [{id: string, name: string, version: number, evidence: string, note: string|null,
            behavior: object}], backend_used: "native"}"#,
    ),
    (
        "ble_peripheral",
        r#"{state: "off"|"starting"|"advertising"|"connected"|"rejoining"|"failed", name: string|null, address: string|null, group: string|null,
            central: string|null, subscribed: [string], services: [{uuid: string, characteristics: [{uuid: string, properties: [string],
            value: string}]}], backend_used: "native"}"#,
    ),
    (
        "prototype",
        r#"{id?: string, revision?: integer, uploaded?: [string], saved?: object|[object]|null, pin?: object|null, pin_error?: string, deleted?: boolean, cleared?: integer,
            advanced_ms?: integer, fired?: integer|null, delivered?: string, queued?: string, simulated?: boolean, items?: [object], media_sent?: string, item?: string, path?: string, bytes?: integer, sha256?: string,
            into?: string, removed?: [string], device?: string|object, device_revision?: integer|null, dismissed?: [string],
            event?: {sequence: integer, kind: string, name: string|null, payload: any}|null, timed_out?: boolean, waited_ms?: integer,
            preview?: {running: boolean, url?: string, page_url?: string, port?: integer}, connected?: boolean, supported_commands?: [string]|null,
            via?: "host_art"|"ctrlproxy"|"prototype_agent", restarted?: boolean, ended?: [string], stood_in?: [object],
            screen?: {drawn: boolean, first_frame_ms: number|null, last_frame_ms: number|null, settled: boolean, texts: [string]}|null,
            prototypes?: [{id: string, shown: boolean, revision: integer|null, revisions: [{revision: integer, operation: "show"|"patch",
            device_revision: integer|null, time_ms: integer, bytes: integer}], events: {pending: integer, last_sequence: integer|null, dropped: integer}|null}]|object,
            backend_used: "native"}"#,
    ),
    (
        "push_file",
        r#"{host_path: string, device_path: string, bytes: integer, backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "pull_file",
        r#"{device_path?: string, host_path?: string, bytes?: integer, bundle_id?: string,
            apks?: [{device_path: string, host_path: string, bytes: integer}], backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "system",
        r#"{dnd: "off"|"priority"|"alarms"|"none"|null, animation_scale: number|null, animation_scales: {window: number|null,
            transition: number|null, animator: number|null}, brightness: number|null, brightness_auto: boolean|null,
            screen_timeout_ms: integer|null, commands: [string]}"#,
    ),
    (
        "content",
        r#"{action: "query"|"insert"|"update"|"delete"|"call", uri: string, command: string, backend_used: "native"|"stock", fallback_reason?: string,
            columns?: [string], count?: integer, rows?: [{*: string|null}], output?: string,
            result?: string|null, bundle?: {*: string|null}|null}"#,
    ),
    (
        "seed",
        r#"{namespace: string, backend_used: "native"|"stock", fallback_reason?: string, notes?: [string],
            removed: {contacts?: integer, calendar?: integer, call_log?: integer, sms_inbox?: integer},
            inserted: {contacts?: integer, calendar?: integer, call_log?: integer, sms_inbox?: integer}}"#,
    ),
    (
        "widgets",
        r#"{count?: integer, providers?: [{provider: string, package: string, user: integer, min: {width: number, height: number, unit: string},
            min_resize: {width: number, height: number, unit: string}, update_period_ms: integer, resize_mode: number,
            categories: [string], zombie: boolean}], widgets?: [{id?: integer, provider?: string|null, user?: integer,
            host?: {package: string, id: integer}, simee_bound?: boolean, name?: string|null, bounds?: object, texts?: [string],
            class?: string}], skipped?: integer, id?: integer, provider?: string, host?: {package: string, id: integer}, on_home_screen?: boolean,
            removed?: boolean, backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "ime",
        r#"{action: "list"|"enable"|"disable"|"set"|"current"|"reset", current: string|null, enabled: [string],
            installed?: [string], previous?: string|null, commands: [string], backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "clock",
        r#"{auto_time: boolean|null, epoch_s: integer, time_zone: string|null, utc_offset: string|null, utc_offset_s: integer|null, host_epoch_s: integer,
            skew_s: integer, commands: [string]}"#,
    ),
    ("clipboard_get", "{text: string, url?: string, types?: [string]}"),
    ("clipboard_set", "{warning?: string, unparked?: boolean}|null"),
    (
        "locale",
        "{setting: string, value: [string]|string|boolean|null, bundle_id?: string, commands: [string], restarted: boolean, \
         restart_ms?: integer, note: string}",
    ),
    (
        "add_media",
        "{added: [{path: string, kind: string, format: string, name?: string, replaced?: boolean, device_path?: string, scan?: string|null, \
         uri?: string|null, indexed?: boolean|null, asset_id?: string|null, reason?: string, warning?: string}], album?: string, \
         commands?: [string], note?: string}",
    ),
    (
        "add_files",
        "{added: [{path: string, format: string, mime: string, name: string, replaced?: boolean, device_path: string, uri: string|null, \
         scan?: string|null, indexed?: boolean, listed?: boolean}], location: string, directory: string, commands?: [string], \
         note: string}",
    ),
    ("increase_contrast", "{on: boolean, backend_used: \"native\"|\"stock\"}"),
    (
        "accessibility",
        "{fields: {*: {supported: boolean|string, needs_relaunch: boolean, rendered_in_captures: boolean|null, note: string|null, \
         value?: string|boolean|number|null}}, commands: [string], \
         blocking_prompt?: {package: string, activity: string}}",
    ),
    (
        "accessibility_reset",
        "{fields: {*: {supported: boolean|string, needs_relaunch: boolean, rendered_in_captures: boolean|null, note: string|null, \
         value?: string|boolean|number|null}}, commands: [string]}",
    ),
    ("dynamic_island", "null"),
    ("backlight", "{on: boolean, backend_used: \"native\"}"),
    ("keyboard_language", "null"),
    ("hardware_keyboard", "{on: boolean, backend_used: \"native\"|\"stock\"}"),
    (
        "keyboard_layout",
        "{layout: string|null, hw: string|null, input_source: string|null, keyboards: [string], previous: [string], commands: [string], \
         switched_to: string|null, known: [string], restore_to?: {*: [string]|null}}",
    ),
    ("ca_debug", "null"),
    ("ca_debug_state", "[{id: integer, option: string, label: string, on: any}]"),
    ("reset_keychain", "null"),
    (
        "device_diagnose",
        r#"{device: string, name: string, state: string, status: "ok"|"warn"|"fail",
            findings: [{id: string, status: "ok"|"info"|"warn"|"fail", finding: string, evidence: any,
                fix: {kind: "command", command: string} | {kind: "method", method: string, params: object} | {kind: "doc", doc: string}|null}]}"#,
    ),
    (
        "keychain_items",
        r#"{bundle_id: string, groups: [string], items?: [{class: string, group: string|null, account?: string, service?: string,
            server?: string, label?: string, tag?: string, port?: integer, accessible: string|null, synchronizable: boolean,
            created: string|null, modified: string|null}], deleted?: [object], note?: string,
            backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    ("memory_warning", "null | {scope: \"device\", backend_used: \"native\", note?: string}"),
    ("notify", "null | {name: string, state: number|null, backend_used: \"native\"}"),
    // Android's enroll (#2473) answers what it did; every action says what it was (#4207).
    (
        "biometric",
        "{enrolled: boolean, finger_id: integer, enrolled_before: integer, enrolled_count: integer, touches: integer, \
         taps: [string], pin_entries: integer} | {action: string, face?: boolean, finger_id?: integer, note?: string, enrolled?: boolean, enrolled_count?: integer, enrolled_before?: integer, already?: boolean}",
    ),
    // Android intents and app links over adb (#2440).
    (
        "intent",
        r#"{kind: "start"|"broadcast"|"service", command: string, intent?: string, result?: integer, status?: string,
            activity?: string, launch_state?: string, total_time_ms?: integer, warning?: string, dry_run?: boolean,
            handlers?: [{package: string, activity?: string, service?: string, receiver?: string}],
            resolved?: {package: string, activity: string}|null, preferred?: {package: string, activity: string}|null,
            chooser?: boolean, backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "app_links",
        // iOS (#3052) adds each domain's approvals, mode, last check, error, override and whether swcd registered it.
        r#"{links: {package: string, id: string|null, signatures: [string], domains: [{domain: string, state: string,
            mode?: string|null, site_approval?: string, user_approval?: string, updating?: boolean, override?: boolean,
            last_checked?: string|null, error?: string|null, registered?: boolean}],
            users: [{user: number, link_handling_allowed: boolean|null, enabled: [string], disabled: [string]}]},
            commands: [string], backend_used: "stock"|"native"}"#,
    ),
    ("exec", "{pid: integer|null, stdout: string, stderr: string, exit_code?: integer|null, truncated?: boolean}"),
    (
        "logs",
        "[string] | {stream_stopped: boolean, lines: [string]} | {lines: [string], buffers?: [string], cleared?: boolean, backend_used: string, fallback_reason?: string, warning?: string}",
    ),
    (
        "processes",
        "[{pid: integer, ppid: integer, cpu: number, rss_kb: integer, elapsed: string, name: string, path: string, package?: string|null}]",
    ),
    ("kill", "null"),
    (
        "connections",
        "[{pid: integer|null, process: string, protocol: string, local: string, remote: string, state: string, uid?: integer, bytes_in?: integer, bytes_out?: integer, opened?: integer, host?: string} | {kind: string, id: integer, name: string, type: string, rcode: string|null, addresses: [string], cnames: [string], asked: integer|null, answered: integer|null}]",
    ),
    ("traffic", "[{pid: integer|null, process: string, bytes_in: integer, bytes_out: integer, uid?: integer}]"),
    (
        "mem_leaks",
        "{...@mem, leak_count: integer, stacks: boolean, leaks: [object], nodes?: integer|null, malloced_bytes?: integer|null,
            leaked_bytes?: integer|null, note?: string, listed_count?: integer, truncated?: boolean, abi?: string}",
    ),
    (
        "mem_heap",
        "{...@mem, classes: [object], zones?: integer|null, nodes?: integer|null, bytes?: integer|null, class_count?: integer,
            heaps?: [{heap: string, nodes: integer, bytes: integer}], record?: @record, note?: string, retained?: object,
            retained_error?: string}",
    ),
    (
        "mem_vmmap",
        "{...@mem, regions: [object], total: object|null, readonly_libraries?: object, writable_regions?: object,
            malloc_zones?: [object], malloc_total?: object|null, rollup?: object}",
    ),
    (
        "mem_meminfo",
        "{...@mem, total_pss_bytes: integer, total: object, categories: [object], dalvik_details?: [object], objects: {*: integer}}",
    ),
    (
        "mem_alloc_sites",
        "{...@mem, total_bytes: integer, live_bytes: integer, record_count: integer, site_count: integer, truncated: boolean,
            sites: [{count: integer, bytes: integer, zygote_count: integer, sizes: [{size: integer, count: integer}],
            stack: [{address: string, image?: string, offset?: string}]}], note: string}",
    ),
    (
        "ui_updates",
        "{platform: string, framework: string, source: string, app: string, duration_ms: integer, exact: boolean, frames: integer|null,
            passes: integer|null, updates: integer, skips: integer|null, update_ms: number|null,
            nodes: [{name: string, file: string|null, line: integer|null, updates: integer, skips: integer|null, total_ms: number|null,
            causes: [string], cause?: {*: integer}|null}], truncated: integer, per_frame: [{t_ms: number, updates: integer, update_ms: number}]|null,
            record: string|null, limits: [string]}",
    ),
    (
        "method_trace",
        "{platform: string, framework: string, source: string, app: string, pid: integer, duration_ms: integer, exact: boolean,
            trace_bytes: integer, records: integer, calls: integer, composable_calls: integer,
            composables: [@trace_node], composables_truncated: integer, methods: [@trace_node], methods_truncated: integer,
            threads: [{id: integer, name: string, calls: integer}], limits: [string]}",
    ),
    (
        "profile_vm",
        "{platform: string, requested_hz: number, rate_hz: number, duration_ms: integer, vcpus: integer, rounds: integer,
            missed_rounds: integer, slowed: integer, unreadable: integer, dropped: integer, samples: integer,
            overhead: {fraction: number, per_sample_ns: integer},
            shares: {kernel: integer, user: integer, idle: integer, kernel_of_busy: number}, kernel_symbols: boolean,
            top: [{function: string, kind: \"kernel\"|\"native\"|\"jit\"|\"unknown\", samples: integer, share_of_busy: number}],
            raw: string, folded: string, trace: string, limits: [string]}",
    ),
    (
        "touch_latency",
        r#"{gesture: "tap"|"swipe", n: integer, missed: integer, median_ms: number|null, p90_ms: number|null,
            p99_ms: number|null, max_ms: number|null, x: number, y: number}"#,
    ),
    (
        "mem_history",
        "{...@mem, events: [{event: string, start: string, end: string, size: integer|null, stack: [@frame]}], address: string}",
    ),
    (
        "hang_watch",
        "{watching: boolean, pid: integer, bundle_id: string|null, threshold_ms?: integer, events?: [{seq: integer, kind: string, source?: string, stall_kind?: string, pid: integer, bundle_id: string|null, threshold_ms: integer, stalled_ms?: integer, at_ms: integer, stack: string|null, error: string|null}]}",
    ),
    ("containers", "[{bundle_id: string, data: string|null, bundle: string|null, data_bytes: integer|null, bundle_bytes: integer|null}]"),
    ("ls", "[{name: string, dir: boolean, bytes: integer}]"),
    ("read", "{bytes: integer, base64: string, text: string|null}"),
    ("write", "null"),
    ("rm", "null"),
    ("du", "{bytes: integer}"),
    ("clear_container", "null"),
    ("defaults_read", "string"),
    ("defaults_write", "null"),
    ("prefs_stores", "[@store]"),
    ("prefs_read", "[{store: @store, values?: {*: object}, error?: string}]"),
    ("prefs_write", "{...@prefs_change, key: string}"),
    ("prefs_delete", "{...@prefs_change, key: string}"),
    ("prefs_batch", "{...@prefs_change, keys: [string]}"),
    (
        "prefs_watch",
        "{cursor: string, events: [{store: string, key: string, old: object|null, new: object|null, at: string}], ended?: boolean,
            reset?: boolean, missed?: integer}",
    ),
    (
        "sdk_events",
        r#"{events: [{bundle_id: string, kind: string, seq: integer, event: object}], cursor: string|null, dropped: integer,
            connected: boolean, backend_used: "native"}"#,
    ),
    (
        "observe",
        r#"{wire: integer, frame: string, platform: string, device: string, epoch: string, seq: integer, captured_ns: integer,
            device_uptime_ms: integer, source: string, read_ms: integer, automation?: boolean, displays: [object], focus: {window: integer, node: string}|null,
            errors?: [{pid: integer|null, app: string|null, error: string}], keyboard?: object,
            a11y_focus?: {window: integer, node: string}|null, primary_window?: {window: integer, app: string|null}|null,
            window_state?: {package: string|null, class: string|null}, foreground_activity?: string|null,
            screen_identity?: {platform: "android"|"ios", source: "heuristic"|"sdk", confidence: "high"|"medium"|"low", key: string,
                               components: {bundle_id?: string, navigation_route?: string, navigation_title?: string, selected_tab?: string, modal_class?: string, modal_title?: string,
                               presentation?: string, focused_element_id?: string, keyboard_visible?: boolean}}|null,
            hidden_regions?: [{window: integer, bounds: @bounds, reason: string, area_percent: number}],
            suggestions?: [{type: "input"|"toggle"|"scroll"|"navigation"|"action", label: string|null, confidence: number, method: "tap"|"swipe",
                            params: object, window: integer, key: string}],
            scope?: {applied: [string], nodes_before: integer, nodes_after: integer, app?: string, region?: object},
            view?: {name: "automobile"|"raw", display: integer, api: integer|null}, incomplete?: string, truncation?: [string], sources?: [string],
            covered?: [{window: integer, node: string, label: string, bounds: @bounds, by: {window: integer, node: string, label: string},
            nodes: [object], nodes_omitted?: integer}], covered_omitted?: integer, other_displays?: [object],
            screenshot?: {png?: string, width: number, height: number, captured_ns: integer, seq: integer, skew_ms: integer|null, backend_used?: string, fallback_reason?: string},
            supplement?: {merged: boolean, source?: string, reason?: string, window?: integer, nodes?: integer, package?: string, why?: string},
            windows: [{id: integer, kind: string, app?: string|null, bounds: @bounds, display: integer, layer: integer, active: boolean,
            focused: boolean, incomplete?: string, hash: string, root: object|null}], backend_used: "native"|"stock"}"#,
    ),
    ("watch", "{cursor: string|null, frames: [object], reset?: boolean, ended?: boolean, error?: string, screenshot?: {png?: string, width: number, height: number, captured_ns: integer, seq: integer, skew_ms: integer|null, backend_used?: string, fallback_reason?: string}}"),
    ("observe_stop", "{stopped: boolean, watch_ended: boolean}"),
    ("act", "{accepted: boolean, offered: boolean|null, window: integer, key: string, action: string, value?: string|null, secure?: boolean, verified?: boolean, warning?: string, via?: string, ax_error?: integer, at?: {x: number, y: number}, no_tap?: string, may_have_run?: boolean, gesture?: string, note?: string, custom_actions?: [string], link?: string|null, backend_used?: string, settle?: object, system_alerts?: object}"),
    ("global_action", "{accepted: boolean, action: string, via?: string, showing?: boolean, warning?: string}"),
    (
        "keyboard",
        r#"{shown: boolean, type: string|null, return_key: string|null, return_label: string|null, window: integer|null,
            hidden?: boolean, warning?: string, backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "focus_navigate",
        r#"{success: boolean, status: "focused"|"max_steps"|"stuck", steps: integer, selected: boolean,
            path: [{text?: string, content_desc?: string, resource_id?: string, descendant_label?: string, bounds: @bounds, window: integer, node: string}],
            focused_element: object|null, message?: string, blocked_by?: "ime"|"editable", escapes?: ["back"|"tab"],
            backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "screen_reader_nav",
        r#"{reader: "talkback"|"voiceover", action: string, via: "gesture"|"action", gesture: string|null, count: integer, sent: integer,
            moves: integer|null, moved: boolean|null, changed?: boolean|null, focused: object|null, visited?: [object], note?: string,
            focus_error?: string, backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "ime_action",
        r#"{action: "go"|"search"|"send"|"done"|"next", return_key: string|null, via: string, warning?: string,
            software_keyboard?: "brought up", backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    ("system_alert_policy", r#"{mode: "off"|"report"|"allow"|"deny"|"allow_once", match: [{text_contains?: string, button?: string, leave?: boolean}]}"#),
    (
        "system_alert",
        r#"{alert: null|{kind: "anr"|"crash"|"permission"|"location"|"paste"|"chooser"|"other", title: string|null, message: string|null,
            buttons: [{window: integer, key: string, label: string|null, kind: "allow"|"allow_once"|"deny"|"other", id?: string,
            bounds: @bounds|null}], window: integer|null, process?: string, system_process: boolean},
            pressed?: {window: integer, key: string, label: string|null, kind: string, id?: string, bounds: @bounds|null}, via?: string,
            backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "wait_for",
        r#"{for: "appear"|"disappear"|"clickable"|"focused"|"text_equals"|"count_stable"|"stable", matched: boolean, waited_ms: integer,
            polls: integer, target?: object, count?: integer, reason?: string, on_screen?: [string],
            backend_used?: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "nav_graph",
        r#"{app: string, current: string|null, start: string|null, recording: boolean,
            screens: [{id: string, source: string, activity: string|null, visits: integer, first_seen_ms: integer, last_seen_ms: integer}],
            transitions: [{id: integer, from: string, to: string, method: string, params: object, replayable: boolean, count: integer,
            failures: integer, last_seen_ms: integer}]}"#,
    ),
    (
        "navigate_to",
        r#"{reached: boolean, screen: string, current: string|null, path: [string], steps: integer, duration_ms: integer, error?: string}"#,
    ),
    (
        "explore",
        r#"{app: string, stopped?: string, interactions?: integer, screens?: [string], new_screens?: [string], new_transitions?: integer,
            coverage?: {pressed: integer, found: integer, percent: integer}, current?: string|null, duration_ms?: integer,
            holds?: integer, transitions?: [{id: integer, from: string, to: string, holds: boolean, ended: string|null, error?: string}],
            dry_run?: boolean, found?: integer,
            plan?: [{method: string, params: object, label: string|null, score: number, leads_to: string|null}]}"#,
    ),
    (
        "fold_stress",
        r#"{app: string, seed: integer, cycles: integer, passed: boolean, canceled?: boolean, steps: integer, checks: integer,
            screens: {closed: {width: integer, height: integer}|null, open: {width: integer, height: integer}}, hinge: number, duration_ms: integer,
            failure?: {step: integer, cycle: integer, kind: "sweep"|"stop"|"reversal", moves: [{to: number, ms: integer, rest: boolean}], angle: number,
            id: "not_running"|"not_in_front"|"wrong_screen"|"no_window"|"window_size"|"other_screen"|"outside", finding: string, evidence: object,
            crash: object|null, screenshot: string|null}, again?: {bundle_id: string, seed: integer, cycles: integer}}"#,
    ),
    (
        "share_sheet",
        r#"{kind?: "android_intentresolver"|"android_legacy"|"ios_activity_view_controller", collapsed?: boolean,
            targets?: [{label: string, title: string, kind: "app"|"direct"|"action", app_id?: string, position?: object, suggested?: boolean, bounds: @bounds}],
            selected?: object, closed?: boolean, choices?: [string], backend_used?: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "set_ui_state",
        r#"{set: boolean, fields: [{selector: object, kind: "text"|"switch"|"wheel"|"menu"|null, ok: boolean, changed: boolean,
            verified: boolean|null, observed?: string, normalized?: boolean, error?: string, not_attempted?: boolean}],
            changed: integer, waited_ms: integer, backend_used?: "native"|"stock", fallback_reason?: string}"#,
    ),
    ("hit_test", "{hit: boolean, window: integer|null, key: string|null, node: object|null, seq: integer}"),
    (
        "foreground",
        r#"{bundle_id: string|null, pid: integer|null, activity: string|null, task_id: integer|null, user: integer|null,
            screen_on: boolean|null, locked: boolean|null, keyguard_showing: boolean|null, secure: boolean|null,
            rotation: number|null, orientation: string|null, app_switcher: boolean|null, backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "wake_and_unlock",
        r#"{unlocked: boolean, was_asleep: boolean, was_locked: boolean, steps: ["wake"|"dismiss"|"enter_pin"], state: object,
            backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    ("db_list", "[{path: string, name: string, container: string, bytes: integer, wal_bytes: integer|null, readable: boolean|null, empty: boolean|null}]"),
    (
        "db_tables",
        "[{name: string|null, type: string|null, sql: string|null, columns: [{name: any, type: any, not_null: boolean, default: any, pk: integer, \
         attribute?: string, attribute_type?: string|null, relationship?: string}], entities?: [string]}]",
    ),
    (
        "db_query",
        "{columns: [string], rows: [[any]], row_count: integer, truncated: boolean, token: string|null, other_sets?: integer, note?: string} \
         | {unchanged: boolean, token: string}",
    ),
    (
        "db_exec",
        r#"{changes: integer|null, columns: [string], rows: [[any]], truncated: boolean, app: "untouched"|"stopped", running: boolean|null,
            through: "sqlite_locking", note: string}"#,
    ),
    (
        "crash_reports",
        "[string] | [{at: string|null, kind: \"crash\"|\"watchdog\"|\"anr\"|\"native_crash\"|\"incomplete\", tag: string|null, process: string|null, pid: integer|null, package: string|null,
            summary: string|null, path?: string, report?: string}] | {reports: [string], details?: [object], pending: boolean|null, pending_unknown?: string,
            unreported: [{pid: integer, process: string, reason: string}]}",
    ),
    (
        "stand_ins",
        r#"{stand_ins: [{app: string, feature: string, instead: string, evidence: string, at: string}],
            backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    ("logs_watch", "{cursor: string, lines: [string], more?: boolean, missed?: boolean, rebooted?: boolean}"),
    (
        "failures_watch",
        "{cursor: string, failures: [{at: string, kind: \"crash\"|\"anr\"|\"native_crash\"|\"watchdog\", tag: string, process: string|null, pid: integer|null,
            package: string|null, summary: string|null, report: string, path?: string}], missed_possible?: boolean, rebooted?: boolean, incomplete?: string}",
    ),
    (
        "info",
        r#"{device: @device, data_path?: string, runtime_root?: string|null, avd_dir?: string|null, system_image?: string|null,
            profile?: @profile|null, running?: object|null, input?: object|null,
            disk_full?: [{disk: string, writes: integer, seconds: integer, image: string}]}"#,
    ),
    (
        "network_shape",
        r#"{profile: @shape, proxy_port: integer|null, injected: boolean, inject_mode: "none"|"launchd"|"boot", boot_injected?: boolean,
            reboot_required?: boolean, profile_path?: string,
            commands?: [string], fail?: @net_fail, dns_flushed?: boolean, warnings?: [string]}"#,
    ),
    (
        "network_state",
        "{profile: @shape, fail?: @net_fail, proxy_port: integer|null, injected: boolean, boot_injected: boolean, network_status?: [string],
            inspecting?: boolean, pinned?: [string], trust_note?: string, inspected_by?: integer, stale?: {pid?: integer, since_ms?: integer,
            ca_sha256?: [string], proxy_port?: integer|null, guest_proxy?: string|null, trusted?: boolean, note: string}}",
    ),
    (
        "network_flows",
        r#"[@flow] | {flows: [@flow], first_seq: integer, next_seq: integer, dropped: integer, seq_status?: "dropped"|"not_yet", note?: string}"#,
    ),
    (
        "network_stats",
        "{requests: integer, errors: integer, error_rate: number, avg_ms: integer|null, p50_ms: integer|null, p95_ms: integer|null,
            bytes_up: integer, bytes_down: integer, next_seq: integer, dropped: integer, hosts: [{scheme: string|null, host: string, port: integer,
            requests: integer, errors: integer, error_rate: number, avg_ms: integer|null, p50_ms: integer|null, p95_ms: integer|null,
            bytes_up: integer, bytes_down: integer, endpoints: [{method: string, path: string|null, requests: integer, errors: integer,
            error_rate: number, avg_ms: integer|null, p50_ms: integer|null, p95_ms: integer|null, bytes_up: integer, bytes_down: integer}]}]}",
    ),
    (
        "network_har",
        "{path: string, bytes: integer, entries: integer, tunnels_skipped: integer, flows_dropped: integer, bodies_dropped: integer,
            headers_dropped: integer, bodies_truncated: integer, bodies: boolean, reveal: boolean, note?: string}",
    ),
    ("network_mock", "{rules: integer, file: string|null, inspecting: boolean, note?: string}"),
    ("network_mocks", "{rules: [object], hits: [{id: string, hits: integer, ended: boolean}], file: string|null, error: string|null, inspecting: boolean}"),
    ("network_breakpoints", "{rules: integer, inspecting: boolean, note?: string}"),
    (
        "network_paused",
        r#"{paused: [{id: string, breakpoint: string, stage: "request"|"response", method: string, host: string, path: string,
            request_headers: [[string]], started_ms: integer, held_ms: integer, timeout_ms: integer, remaining_ms: integer,
            status?: integer, response_headers?: [[string]]}], breakpoints: [object], inspecting: boolean}"#,
    ),
    ("network_release", r#"{released: string, breakpoint: string, stage: "request"|"response", edited: boolean, held_ms: integer}"#),
    (
        "network_replay",
        "{flow: integer, new_flow: integer|null, method: string, url: string, protocol: string, status: integer|null, status_text: string|null, outcome: string,
            error: string|null, millis: integer, ttfb_ms: integer|null, request_body_size: integer, response_headers: [[string]],
            response_body_size: integer|null, content_type: string|null, response_body: @body|null, trailers_dropped: integer}",
    ),
    (
        "network_inspect",
        r#"{inspecting: boolean, proxy_port?: integer, guest_proxy?: string, ca?: {label: string, subject: string, sha256: string, not_after: integer,
            certificate: string}, trust?: string, trust_note?: string, body_limit?: integer, was_inspecting?: boolean,
            ca_removed?: boolean, proxy_cleared?: boolean, recovered?: boolean, note?: string}"#,
    ),
    ("network_clear", "null|{injected: boolean, boot_injected: boolean, reboot_required: boolean}"),
    (
        "port_reverse",
        r#"{running: boolean, reverses: [{device_port: integer, host_port: integer, recorded: boolean, active: boolean|null, reachable?: boolean|null, unreachable_reason?: string}], note?: string}"#,
    ),
    ("fault", r#"{kind: string, commands: [string], state: {...@fault_state_fields}, bucket?: string, inactive?: boolean|null, note?: string, ballast_bytes?: integer, memory_mb?: integer, already?: boolean, profile?: string, on?: boolean, steps?: [string], results?: [object]}"#),
    ("fault_state", "{...@fault_state_fields}"),
    (
        "integrity",
        r#"{signals: [{id: string, family: "root"|"emulator", description: string, active: boolean, changeable: boolean}],
            seen_by: "apps"|"adb", changed?: [string], unchanged?: [string], note?: string}"#,
    ),
    (
        "app_ops",
        r#"{bundle_id: string, ops?: [{op: string, mode: string, scope: "uid"|"package"|null, detail: string|null}], op?: string, mode?: string, scope?: "uid"|"package"|null, previous_mode?: string, changed?: boolean, backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "notifications",
        r#"{count: integer, notifications: [{key: string, bundle_id: string, id: integer, tag: string|null, channel: string|null, importance: integer|null, title: string|null, text: string|null, sub_text: string|null, big_text: string|null, lines: [string], conversation_title: string|null, entries: [{sender: string|null, text: string|null}], ongoing: boolean, clearable: boolean, group_summary: boolean, picture: boolean, actions: [string], posted_ms: integer|null, updated_ms: integer|null}], backend_used: "native"|"stock", fallback_reason?: string} | {count: integer, notifications: [{key: string, bundle_id: string, app: string|null, identifier: string, title: string|null, subtitle: string|null, text: string|null, thread: string|null, posted_ms: integer, updated_ms: integer}], source: "store", backend_used: "native"} | {count: integer, notifications: [{app: string|null, title: string|null, text: string|null, time: string|null, stacked: boolean}], source: "screen", warning?: string, fallback_reason?: string, backend_used?: "native"}"#,
    ),
    (
        "notifications_watch",
        r#"{cursor: string, added: [{key: string, bundle_id: string, id: integer, tag: string|null, channel: string|null, importance: integer|null, title: string|null, text: string|null, sub_text: string|null, big_text: string|null, lines: [string], conversation_title: string|null, entries: [{sender: string|null, text: string|null}], ongoing: boolean, clearable: boolean, group_summary: boolean, picture: boolean, actions: [string], posted_ms: integer|null, updated_ms: integer|null, again: boolean}], removed: [{key: string, bundle_id: string|null}], backend_used: "native"|"stock", fallback_reason?: string} | {cursor: string, added: [{key: string, bundle_id: string, app: string|null, identifier: string, title: string|null, subtitle: string|null, text: string|null, thread: string|null, posted_ms: integer, updated_ms: integer, again: boolean}], removed: [{key: string, bundle_id: string|null}], source: "store", backend_used: "native"}"#,
    ),
    (
        "notification",
        r#"{action: "find"|"wait"|"tap"|"dismiss"|"reply"|"clear_all", notification?: object, cursor?: string, absent?: boolean, button?: string, cleared?: [object], kept?: integer, source?: "store"|"screen", locked?: boolean, waited_ms: integer, warning?: string, backend_used?: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "notification_post",
        r#"{tag: string, notification: {key: string, bundle_id: string, id: integer, tag: string|null, channel: string|null, importance: integer|null, title: string|null, text: string|null, sub_text: string|null, big_text: string|null, lines: [string], conversation_title: string|null, entries: [{sender: string|null, text: string|null}], ongoing: boolean, clearable: boolean, group_summary: boolean, picture: boolean, actions: [string], posted_ms: integer|null, updated_ms: integer|null}, backend_used: "native"|"stock", fallback_reason?: string} | {via: "push", bundle_id: string, note: string, backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "notification_policy",
        r#"{listeners: [string], dnd_access: [string], changes: [{listener?: string, allowed?: boolean, dnd_access?: boolean, notifications_enabled?: boolean, bundle_id?: string}], bundle_id?: string, notifications_enabled?: boolean|null, notifications_error?: string, importance?: string|null, channels?: [{id: string, name: string|null, importance: integer|null}]|null, channels_error?: string, backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "app_compat",
        "{bundle_id: string|null, count: integer, changes: [{id: integer, name: string|null, enable_since_target_sdk: integer|null, disabled: boolean, \
         logging_only: boolean, overridable: boolean, override: boolean|null}]} | {action: string, bundle_id: string, \
         changes: [{change: string, name: string|null, result: string, already: boolean}], app_killed: boolean}",
    ),
    (
        "inspect_ca",
        r#"{ca: {label: string, subject: string, issuer: string, sha256: string, not_before: integer, not_after: integer, expires: string,
            expired: boolean, certificate: string}|null, directory: string, devices: [{platform: string, device: string, inspecting: boolean,
            pid: integer, since_ms: integer, proxy_port: integer|null, ca_sha256: [string], current: boolean}], note?: string}"#,
    ),
    (
        "certs",
        r#"{platform: "android"|"ios", system: integer, user: integer, certs: [{sha256: string, label: string, subject: string,
            issuer: string, not_before: integer, not_after: integer, expires: string, expired: boolean, is_ca: boolean,
            store: "system"|"user", removable: boolean, simee: boolean, file?: string|null, added?: boolean, disabled?: boolean|null, declared?: boolean|null}],
            inspection_ca: {present: boolean, trusted: boolean|null, sha256: string|null, subject: string|null, expires: string|null, known_sha256: [string]},
            notes: [string], system_store?: string, overlay?: boolean}"#,
    ),
    (
        "cert_install",
        r#"{installed: boolean, already: boolean, sha256: string, label: string, subject: string, store: "system"|"user",
            file?: string, note?: string}"#,
    ),
    (
        "cert_remove",
        r#"{removed: [{store: "system"|"user", file?: string}], sha256: string, label: string, subject: string, note?: string}"#,
    ),
    ("audio_state", "{settings: object|null, muted: boolean, host_devices: [object]|null}"),
    ("audio_volume", "null"),
    ("audio_route", "null"),
    (
        "audio_capture_start",
        r#"{capture_id: string, started: object, permission?: {name: string, state: "granted"|"likely_missing"|"unknown", note: string|null}, warning?: string}"#,
    ),
    (
        "audio_capture_stop",
        r#"{frames?: integer, sample_rate?: integer, duration_ms?: integer, rms?: number, peak?: number, dbfs?: number, path?: string|null,
            error?: string, channels?: integer, dropped_frames?: integer, format?: string|null, peak_hz?: number|null,
            silence_ms?: integer, gaps?: [{start_ms: integer, duration_ms: integer}], gap_count?: integer,
            degraded?: {since_ms: integer, failures: integer, message: string},
            permission?: {name: string, state: "granted"|"likely_missing"|"unknown", note: string|null}, warning?: string}"#,
    ),
    ("audio_mute", "{muted: boolean}"),
    (
        "mic_source",
        r#"{source: "off"|"silence"|"tone"|"file", hz: number|null, gain: number|null, path: string|null, bundle_id: string|null, note: string,
            loop: boolean|null, delay_ms: integer|null, duration_ms: integer|null, state?: "off"|"waiting"|"playing"|"ended", heard_ms?: integer}"#,
    ),
    (
        "screenshot_compare",
        r#"{same: boolean, recorded: boolean, baseline: string, baseline_path: string, profile: @visual_profile, target: {x: number, y: number, width: number, height: number}} |
            {same: boolean, score: number, changed_pct: number, metric: "pixel"|"ssim"|"delta_e", width: number, height: number,
            compared: integer, differing: integer, antialiased: integer, a?: string, b?: string, recorded?: boolean, baseline?: string, baseline_path?: string,
            baseline_recorded_unix?: integer, profile?: @visual_profile, target?: {x: number, y: number, width: number, height: number}, diff_path?: string|null,
            text_changes?: [{kind: "changed"|"moved"|"appeared"|"disappeared", text: string, was?: string, bounds: @bounds, from?: @bounds}], text_changes_total?: integer, masks: [{x: number, y: number, width: number, height: number}],
            regions: [{rect: {x: number, y: number, width: number, height: number}, kind: "noise"|"content", ssim: number, shift: number,
            pixels: number, node?: {id: string, role: string, label: string|null, identifier: string|null}}]}"#,
    ),
    (
        "gym_check",
        r#"{pass: boolean, score: number, passed: integer, failed: integer, errors: integer, total: integer, judged: integer,
            which: "success"|"precondition", task: string|null, reader_stopped?: boolean, warning?: string, params: {*: string}, device?: string, platform?: "android"|"ios",
            results: [{index: integer, kind: string, status: "pass"|"fail"|"error"|"judge", passed: boolean, detail: string, observed?: any,
            via?: "root"}]}"#,
    ),
    (
        "plan_run",
        r#"{run: string, device: string, plan: string, status: "passed"|"failed"|"canceled"|"interrupted"|"skipped", error?: string, started_ms: integer,
            ended_ms: integer, duration_ms: integer, pid: integer, diverged_step?: integer,
            screens?: {dir: string, compared?: integer, written?: integer, warnings?: [string]}, steps: [{index: integer, tool: string, label?: string,
            status: "passed"|"skipped"|"failed"|"interrupted", attempts: integer, start_ms: integer, end_ms: integer, duration_ms: integer,
            calls: [{method: string, args: object}], error?: string, expected_failure?: boolean,
            expectations?: [{label: string, passed: boolean, error?: string}], capture_file?: string, capture_error?: string,
            divergence?: {windows_missing?: [string], windows_unexpected?: [string], missing: [@screen_element], unexpected: [@screen_element],
                changed: [{expected: @screen_element, found: @screen_element}], expected_screenshot?: string, found_screenshot?: string,
                screenshot_error?: string},
            device?: string, skip_reason?: string, source?: string, ignored?: [string], section?: {lock: string, device_count: integer,
            wait_ms: integer, hold_ms: integer, steps: [{index: integer, tool: string, status: string, attempts: integer, error?: string,
            skip_reason?: string, ignored?: [string]}]}}]}"#,
    ),
    (
        "plan_suite",
        r#"{suite: string, device: string, dir: string, status: "passed"|"failed", total: integer, passed: integer, skipped: integer, failed: integer,
            errors: integer, canceled: integer, interrupted: integer, not_run: integer, started_ms: integer, duration_ms: integer, reruns: [string],
            report: string, results: [{index: integer, plan: string, path: string, name?: string, run?: string,
            status: "passed"|"skipped"|"failed"|"canceled"|"interrupted"|"error"|"not_run", duration_ms?: integer, record?: string, error?: string, rerun?: string}]}"#,
    ),
    (
        "plan_list",
        r#"{dir: string, count: integer, plans: [{plan: string, path: string, name?: string, steps?: integer, error?: string}]}"#,
    ),
    (
        "plan_status",
        r#"{run: string, device?: string, plan?: string, status: "running"|"passed"|"failed"|"canceled"|"interrupted"|"skipped", error?: string,
            started_ms?: integer, ended_ms?: integer, duration_ms?: integer, steps?: [object]}"#,
    ),
    (
        "plan_runs",
        r#"{total: integer, days: integer, runs: [{run: string, plan: string|null, device: string|null, status: string, started_ms: integer, ended_ms?: integer,
            duration_ms?: integer, steps: integer, error?: string, failed_step?: {index: integer, tool: string, label?: string}}],
            plans: [{plan: string, runs: integer, passed: integer, failed: integer, pass_rate: number|null, average_ms: integer|null, deviation_ms: integer|null,
            last_ms: integer, last_status: string, last_started_ms: integer, steps: [{index: integer, tool: string, label?: string, passed: integer, failed: integer,
            pass_rate: number|null, average_ms: integer|null, deviation_ms: integer|null, last_ms: integer, last_status: string, last_started_ms: integer}]}],
            failures: [{plan: string, tool: string|null, label: string|null, index: integer|null, error: string, count: integer, first_started_ms: integer,
            last_started_ms: integer, last_run: string, devices: [string]}]}"#,
    ),
    (
        "record_calls",
        r#"{device: string, recording: boolean, name?: string|null, started_ms?: integer, duration_ms?: integer, calls?: integer, steps?: integer,
            warnings?: [string], touches?: boolean, screens?: {dir: string, written: integer}|null, already_active?: boolean, plan?: string}"#,
    ),
    ("plan_cancel", r#"{run: string, canceled: boolean, status: "running"}"#),
    (
        "prototype_export",
        r#"{id: any, format: "compose"|"swiftui"|"embed"|"web", name?: string, package?: string, warnings: [string], requires?: [string], icons_missing?: [string],
            frame?: string, images_missing?: [string], device?: string, revision?: integer, revisions?: [integer], device_revision?: integer,
            bytes: integer, sha256: string, source?: string, path?: string}"#,
    ),
    (
        "prototype_run",
        r#"{id: string, status: "done"|"step_failed", ok: boolean, steps: [{step: string, ok: boolean, clock_ms: number, event?: object, screen?: object, screenshot?: object, images_missing?: [string], error?: string}], browser?: string,
            screen: {shown: boolean, clock_ms: number, state: object, data: any, stacks: object, pages: object,
            nodes: [{type: string, id?: string, testTag?: string, text?: string, conditional?: boolean}]}, error?: string}"#,
    ),
    (
        "prototype_stamp",
        r#"{id: string, platform: "android"|"ios", package?: string, bundle_id?: string, label: string, link_scheme: string, permissions: [string], icon: "asset"|"monogram"|"template",
            icon_background: string, splash_background?: string, assets: [string], assets_missing: [string], signer?: string,
            template: {name: string, path: string, sha256: string}, path: string, bytes?: integer, sha256?: string, duration_ms: integer}"#,
    ),
    (
        "demo_list",
        r#"{dir: string, benchmarks: string, invalid: integer, clips: [{path: string, feature?: string, title?: string, duration_s?: number,
            needs?: ["macos"|"ios-simulator"|"android-emulator"|"synthetic"], synthetic?: boolean, steps?: integer, error?: string}]}"#,
    ),
    (
        "build_app",
        r#"{status: "built"|"failed"|"timeout"|"no_artifact", built: boolean, tool: "xcode"|"gradle"|"bazel",
            target_os: "ios"|"tvos"|"watchos"|"visionos"|"android"|null, artifact?: string, artifacts?: [string], errors?: [string], exit_code?: integer,
            duration_ms: integer, command: [string], output: string, output_truncated: boolean}"#,
    ),
    (
        "host_app_push",
        r#"{device?: string, name?: string, platform?: "android"|"ios", bundle_id?: string, booted?: boolean, installed?: boolean, launched?: boolean, activity?: string,
            dry_run?: boolean, app?: {platform: "android"|"ios", bundle_id: string, version: string|null},
            devices?: [{device: string, name: string, state: string, supported: boolean, reason?: string}]}"#,
    ),
    (
        "host_app_setup",
        r#"{platform: "android"|"ios", supported: boolean, reason?: string, ready: boolean, dry_run: boolean, needs_confirmation?: boolean, needs_license?: boolean, next?: string,
            items: [object]}"#,
    ),
    (
        "host_app",
        r#"{status: "done"|"step_failed"|"crashed"|"not_started"|"refused"|"timeout"|"exit"|"crash", ok: boolean, platform: "android"|"ios", package?: string, activity?: string, bundle_id?: string, start_ms?: integer,
            steps: [{step: string, ok: boolean, ms: integer, activity?: string, home?: boolean, settled?: boolean, texts: [string], x?: number, y?: number, elements?: [object],
            screenshot?: object, error?: string, stood_in?: [{kind: "service"|"native"|"library"|"outside", name: string, from?: string, harmless?: string}]}],
            stood_in: [{kind: "service"|"native"|"library"|"outside", name: string, from?: string, harmless?: string}], exact: boolean, sandboxed: boolean, network?: boolean,
            refused?: {kind: string, name: string, from?: string}, error?: string, stack?: string, screen: {width: integer, height: integer, dpi?: integer, scale?: number},
            runtime: {release: string, api?: integer, build?: string}, pid: integer, duration_ms: integer, timeout_s: integer, output: string, output_truncated: boolean, backend_used: "native"}"#,
    ),
    (
        "android_test",
        r#"{status: "passed"|"failed"|"no_tests", passed: boolean, summary: string, tests: integer, ok: integer, failures: integer,
            errors: integer, ignored: integer, assumption_failures: integer, duration_ms: integer, list_ms: integer, install_ms: integer, instrumentation: string,
            ending: {kind: "completed"},
            results: [{class: string, test: string, status: "ok"|"failure"|"error"|"ignored"|"assumption_failure", code: integer, current: integer,
            duration_ms: integer, stack?: string}], devices: [{device: string, tests: integer, runs: integer, lost?: string}], notes?: [string],
            backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "host_test",
        r#"{status: "passed"|"failed"|"timeout"|"exit"|"crash"|"no_tests", passed: boolean, summary: string, tests: integer, ok: integer, failures: integer,
            errors: integer, ignored: integer, assumption_failures: integer, duration_ms: integer,
            ending: {kind: "completed"|"timeout"|"exit"|"crash", timeout_s?: integer, exit_code?: integer, signal?: integer, during?: {class: string, test: string}},
            results: [{class: string, test: string, status: "ok"|"failure"|"error"|"ignored"|"assumption_failure", code: integer, current: integer,
            duration_ms: integer, stack?: string}], notes?: [string], prepare_ms?: integer, output: string, output_truncated: boolean, timeout_s: integer,
            runtime?: {release: string, profile: "jvm"|"framework", api: integer|null, path: string}, pids?: [integer], shards?: integer, jobs?: integer,
            bazel?: {command: string, target: string, test_ms: integer|null}, gradle?: {command: string, task: string, reports: integer}, backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "demo_render",
        r#"{clip: string, quality: "draft"|"final", duration_s: number, state: "planned"|"finished", frames: integer, fps: number, width: number,
            height: number, duration_ms: integer, renderer: "software", rendered?: integer, path?: string, bytes?: integer, warnings: [string]}"#,
    ),
    (
        "pools",
        r#"{pools: [{name: string, platform?: "android"|"ios", warm_min?: integer, max?: integer|null, idle_ttl_s?: integer, max_uses?: integer,
            park?: boolean, quarantine_after?: integer, candidates?: [string], requirements?: object|null, reset?: string, draining?: boolean, verdict?: "admit"|"hold"|"backoff", held_by?: string|null,
            members?: [{id: string, state: "creating"|"warming"|"idle"|"assigned"|"resetting"|"quarantined"|"destroying",
            platform: "android"|"ios", uses: integer, idle_since_s: integer, parked: boolean, lost: boolean, failures: integer, created: boolean}],
            next?: [{action: "boot"|"park"|"unpark"|"shutdown"|"retire"|"replace", count?: integer, id?: string, reason?: string}],
            error?: string}]}"#,
    ),
    (
        "pool_run",
        r#"{passes: [{pool: string, verdict?: "admit"|"hold"|"backoff", held_by?: string, actions?: [object], created?: [string], booted?: [string],
            failed?: [{device: string, error: string}], quarantined?: [string], removed?: [string], errors?: [string], error?: string}]}"#,
    ),
    ("pool_set", r#"{name: string, created: boolean, path: string, pool: {platform: "android"|"ios", candidates: [string], warm_min: integer, max?: integer, idle_ttl_s: integer, max_uses: integer, park: boolean, quarantine_after: integer, reset: string, requirements?: object}}"#),
    ("pool_drain", r#"{name: string, draining: boolean, drained: [string], assigned: [string], quarantined: [string], cleanup_pending: [string], errors: [string]}"#),
    ("pool_delete", r#"{name: string, shut_down: [string], deleted: [string], removed: [string]}"#),
    (
        "requirement_resolve",
        r#"{requirement?: @requirement, matches: [{device: string, booted: boolean, held: boolean, hardware?: string, form_factor?: string, runtime?: string, api_level?: integer}],
            device?: string, create?: {hardware?: string, form_factor?: string, runtime?: string, api_level?: integer, clone_of?: string},
            runtimes?: [{runtime: string, release?: string, api_level?: integer}],
            refusal?: {code: string, message: string, retryable: boolean, retry_after_ms?: integer}}"#,
    ),
    (
        "session_open",
        r#"{session: string, state: "open", device: string, platform: "android"|"ios", owner: string, admission: "reuse"|"create",
            requirement: @requirement, lease: {owner: string}, liveness: {one_shot: boolean, idle_s: integer, heartbeat_s?: integer, owner_gone_s?: integer}, receipt: @receipt, created?: boolean, installed?: [string], label?: string, system_alert_policy?: object, artifacts?: object, replayed?: boolean,
            mcp?: {url: string, token_file?: string, token?: string}}"#,
    ),
    (
        "session_close",
        r#"{session: string, state: "closed"|"failed", device: string, platform: "android"|"ios", owner: string, admission: "reuse"|"create", requirement: @requirement,
            lease: {owner: string}, liveness: {one_shot: boolean, idle_s: integer, heartbeat_s?: integer, owner_gone_s?: integer}, receipt: @receipt, released: boolean, reset: boolean, clean: boolean, close_reason: string, reset_error?: string,
            reset_left?: @reset_left, uninstalled?: [string], cleared?: [string], failed?: [{step: string, target: string, error: string}], files_removed?: [string]|null, reset_reason?: "no_baseline"|"baseline_mismatch"|"reset_failed"|"reset_incomplete"|"device_gone"|"remote", already_closed?: boolean, label?: string, system_alert_policy?: object, created?: boolean, installed?: [string]}"#,
    ),
    (
        "session_status",
        r#"{session: string, state: "open"|"closed"|"failed", device: string, platform: "android"|"ios", owner: string,
            admission?: "reuse"|"create", requirement: @requirement, lease: {owner: string}, liveness: {one_shot: boolean, idle_s: integer, heartbeat_s?: integer, owner_gone_s?: integer}, receipt: @receipt, close_reason?: string, label?: string, system_alert_policy?: object,
            released?: boolean, reset?: boolean, clean?: boolean, reset_reason?: "no_baseline"|"baseline_mismatch"|"reset_failed"|"reset_incomplete"|"device_gone"|"remote", reset_error?: string, reset_left?: @reset_left, uninstalled?: [string], cleared?: [string], failed?: [{step: string, target: string, error: string}], files_removed?: [string]|null}|{state: "opening"}"#,
    ),
    (
        "session_watch",
        r#"{cursor: string, more?: boolean, missed_possible?: boolean, events: [{event: "opened"|"closed"|"lapsed"|"device_lost"|"recovered", at_ms: integer, session: string,
            device: string, platform: "android"|"ios", owner: string, label?: string, reason?: string, clean?: boolean, reset_reason?: string}]}"#,
    ),
    (
        "sessions",
        r#"{sessions: [{session: string, state: "open"|"closed"|"failed", device: string, platform: "android"|"ios", owner: string,
            admission?: "reuse"|"create", requirement: @requirement, lease: {owner: string}, liveness: {one_shot: boolean, idle_s: integer, heartbeat_s?: integer, owner_gone_s?: integer}, receipt: @receipt, close_reason?: string, label?: string, system_alert_policy?: object,
            released?: boolean, reset?: boolean, clean?: boolean, reset_reason?: "no_baseline"|"baseline_mismatch"|"reset_failed"|"reset_incomplete"|"device_gone"|"remote", reset_error?: string, reset_left?: @reset_left, uninstalled?: [string], cleared?: [string], failed?: [{step: string, target: string, error: string}], files_removed?: [string]|null}]}"#,
    ),
    (
        "device_incidents",
        r#"{incidents: [{id: string, observed_at_ms: integer, updated_at_ms: integer, device: string, avd_name?: string,
            detection: "watched_process_exit"|"discovery_miss"|"adb_transport_failure"|"adb_server_reset"|"serial_reuse",
            process_exit?: {code: integer|null, signal?: string}, output_tail?: string, output_unavailable?: "adopted", last_adb_state?: string,
            last_frame?: string, session?: {session: string, state: "recovering"|"active"|"awaiting_device"|"released", last_heartbeat_ms: integer,
            has_received_heartbeat: boolean, heartbeat_timeout_ms: integer}, replacement_device?: string,
            runtime?: {identifier: string, root?: string, root_there?: boolean},
            recovery: {policy: {on_loss: boolean, max_attempts: integer}, attempts: [{attempt: integer, outcome: "failed"|"succeeded"}],
            outcome?: "recovered"|"exhausted"|"not_attempted"}}], note?: string}"#,
    ),
    ("session_heartbeat", "{session: string}"),
    ("session_token", "{session: string, device: string, tools: [string], dropped: [string], ttl_s?: integer, mcp: {url: string, token_file: string, token?: string}}"),
    (
        "sdk_capabilities",
        r#"{device: string, bundle_id: string, process: string, declared: [string], capabilities: {capabilities: [{id: string, version: number}]},
            backend_used: "native"}"#,
    ),
    (
        "sdk_request",
        r#"{device: string, bundle_id: string, process: string, kind: string, body: any, backend_used: "native"}"#,
    ),
    ("screen_compare", "{same: boolean, score: number, reasons: [string], threshold: number, keep_text: boolean, a: string, b: string}"),
    (
        "audio_transcribe",
        "{text: string, segments: [{start_ms: integer, end_ms: integer, text: string}], model: string, language: string|null, path: string,
            duration_ms: integer, sample_rate: integer, elapsed_ms: integer}",
    ),
    ("audio_synthesize", r#"{path: string, duration_ms: integer, engine: "espeak-ng", voice: string, rate: integer, cached: boolean}"#),
    (
        "audio_wait",
        r#"{matched: boolean, until: "sound"|"silence"|"tone", waited_ms: integer, at_ms: integer|null, duration_ms: integer|null,
            rms_dbfs: number, loudest_dbfs: number, peak: number, peak_dbfs: number, peak_hz: number|null, threshold_dbfs: number,
            min_ms: integer, warning: string|null, device: string, platform: "android"|"ios"}"#,
    ),
    (
        "camera_sources",
        r#"{permission: {status: string, fix: string|null, action: "none"|"ask"|"open-settings"|"reset-and-ask",
            responsible: {name: string, bundle_id: string|null, path: string, is_self: boolean}|null}, sources: [{source: string, name: string, kind: string, virtual: boolean,
            manufacturer?: string|null, model?: string|null, transport?: string|null, formats?: [object], description?: string,
            supported?: boolean}], ready: {android: {ready: boolean}, ios: {ready: boolean, shim?: string, error?: string}}, cameras_error?: string}"#,
    ),
    ("camera_link", r#"{device: string, applied: "live"|"at_boot", links: [@camera_link], name?: string, note?: string}"#),
    (
        "camera_unlink",
        r#"{device: string, unlinked: [string], now: [{facing: string, source: string}], applied: "live"|"at_boot",
            links: [@camera_link]}"#,
    ),
    ("camera_links", "[@camera_link]"),
    (
        "environment",
        r#"{device: string, environment: string, on: boolean, settings: object, environments: [{name: string, label: string, summary: string}],
            summary?: string, sun_elevation_deg?: number, sun_lux?: number, screen_nits?: number, contrast_ratio?: number,
            shade_contrast_ratio?: number, sunfleck_contrast_ratio?: number, surround_ratio?: number,
            gait?: {cadence: number, hold: string, step_hz: number, stride_hz: number, speed_m_s: number}, paused_at?: number}"#,
    ),
    (
        "device_finish",
        "{device: string, finish: string, custom: boolean, swatches?: [{id: string, label: string, frame: string, back: string}]}
            | {body: string, name: string, swatches: [{id: string, label: string, frame: string, back: string}]}
            | {bodies: [{id: string, name: string, platform: string, form_factor: string}]}",
    ),
    (
        "highlight",
        r#"{device: string, count: integer, shapes: [{type: "rect"|"circle"|"hand_drawn_circle"|"label", bounds: {x: number, y: number, width: number,
            height: number, source_width?: number, source_height?: number}, color?: string, stroke_width?: number, seed?: number, text?: string}],
            ttl_ms: integer, expires_in_ms: integer, backend_used: "native"}"#,
    ),
    ("network_env", "{*: string}"),
    ("console", "[string]"),
    ("battery", "{level: integer, ac: boolean, status: string, health: string, present: boolean}"),
    ("cellular", "{voice: string|null, data: string|null, rssi?: integer}"),
    ("phone_call", r#"[{direction: "inbound"|"outbound", number: string, state: string}]"#),
    (
        "audio_event",
        r#"{kind: string, platform: "android", sent: string, request: {action: "request"|"abandon", gain?: string, usage?: string},
            held: boolean, backend: "guest_agent", limits: [string]}"#,
    ),
    ("sms", "{messages_started: boolean, messages_note?: string, messages_unchecked?: string}"),
    ("sensor", "{name: string, values: [number]} | {sensors: [string]}"),
    ("shake", r#"null|{backend_used: "native"|"stock", fallback_reason?: string}"#),
    ("siri", r#"{backend_used: "native"}"#),
    ("prototype_launch", "{pid: integer, prototype: {port: integer, token: string, agent_version: string, protocol_version: integer, capabilities: [string], app_instance_id?: string}, backend_used: string}"),
    (
        "ctrlproxy",
        r#"{backend_used: "native"|"stock", fallback_reason?: string, installed?: boolean|null|[string], running?: boolean,
            port?: integer|null, ws_url?: string|null, pid?: integer|null, device_id?: string|null, runner_bundle_id?: string|null,
            host_bundle_id?: string|null, adopted?: boolean, waited_ms?: integer, log?: string|null, stopped?: boolean,
            starting?: boolean, was_starting?: boolean, action?: "install"|"enable"|"status"|"remove",
            state?: "missing"|"installed"|"enabled"|"bound"|"answering"|"version_mismatch", version_name?: string|null,
            version_code?: integer|null, version_mismatch?: boolean, enabled?: boolean, bound?: boolean, answering?: boolean,
            services?: [string], services_before?: [string], probe_port?: integer|null, supported_commands?: integer|null, probe_error?: string|null,
            changed?: boolean, disabled?: boolean, uninstalled?: boolean, apk?: string}"#,
    ),
    (
        "motion_trace",
        r#"{sensors: [string], interval_ms: integer, duration_ms: integer, samples: [{t_ms: integer, sensor: string, values: [number]}]}
            | {samples: integer, sensors: [string], duration_ms: integer, restored: boolean}"#,
    ),
    (
        "memory",
        r#"{host_rss_bytes: integer|null, guest_ram_resident_bytes: integer|null, balloon: "none"|"waiting"|"no_driver"|"active", reporting: boolean, balloon_bytes: integer,
            target_bytes: integer, reported_bytes: integer, released_bytes: integer,
            guest: {total_bytes: integer|null, free_bytes: integer|null, available_bytes: integer|null, caches_bytes: integer|null}}"#,
    ),
    (
        "rotate",
        "{orientation?: string, shown?: string, via?: string, fallback_reason?: string, seconds?: number, \
         rotation?: number|null, note?: string, locked?: boolean|null, user_rotation?: number|null}",
    ),
    (
        "fold",
        "{angle?: number|null, angle_source?: string, target?: number, posture?: string, device_state?: string, springboard_posture?: string, folded?: boolean, display?: string, display_source?: string, \
         width?: number, height?: number, postures?: [string], motion?: string, profile?: string|null, band?: string|null, \
         duration?: number|null, orientation?: string|null, seconds?: number, continuous?: boolean, held_s?: integer}",
    ),
    ("xr", "[string]"),
    ("touchpad", "null"),
    ("select", r#"null|{hardware_keyboard?: string, warning?: string, backend_used?: string, fallback_reason?: string}"#),
    ("stylus", "null"),
    ("rotary", "null|{delta: number}"),
    ("vehicle", "null|[@reading]|@reading"),
    ("watch_gesture", "null"),
    ("remote_swipe", "null"),
    ("pointer", "null"),
    ("vision", "{yaw: number, pitch: number, position: [number], pinching: boolean}"),
    ("carplay", "null|{display: string, width: number, height: number}"),
    ("external_display", "{display: string, on: boolean, carplay: boolean, sizes: [string], width?: integer, height?: integer, scale?: number, backend_used?: string, fallback_reason?: string}"),
    ("car_start", "{pid: integer, serial: string, forward_port: integer, forward: string, redir_fallback?: string, resolution: string, dpi: integer, input: string, headless: boolean, handshake: string, server_restarted: boolean, steps: [string]}"),
    ("car_prepare", "{package: string, version: string, files: [string], missing: [{kind: string, wanted: string}], steps: [{step: string, status: string, detail: string}], backend_used?: string, fallback_reason?: string}"),
    ("car_stop", "{pid: integer, was_running: boolean, forward_removed: boolean}"),
];

/// The JSON Schema of a successful `method`'s result, or `None` for a name that isn't in
/// [`METHODS`] (or has no line in `OUTPUTS` yet: a test lists those).
pub fn output_schema(method: &str) -> Option<Value> {
    let (_, spec) = OUTPUTS.iter().find(|(m, _)| *m == method)?;
    METHODS.iter().any(|(m, ..)| *m == method).then(|| parse(spec).unwrap_or_else(|e| panic!("OUTPUTS[{method}]: {e}")))
}

/// [`output_schema`] with each shared type left as `{"$ref": "#/defs/<name>"}` ([`output_def`]), for
/// a file that holds every method's (`clients/methods.json`).
pub fn output_schema_with_refs(method: &str) -> Option<Value> {
    let (_, spec) = OUTPUTS.iter().find(|(m, _)| *m == method)?;
    Some(parse_with(spec, true).unwrap_or_else(|e| panic!("OUTPUTS[{method}]: {e}")))
}

/// `schema`, `method`'s output schema, with the reply it doesn't say: a call that first unparks its device (#653) and
/// has nothing to report answers `{"unparked": true}`, maybe with a `warning`, where it answers null otherwise. For a
/// check of replies ([`mismatch`]); a client's types leave it out. The method table says which methods can: those
/// that take a device and need it running.
pub fn with_unparked(method: &str, schema: Value) -> Value {
    crate::table::register_table();
    let unparks = sim_core::park::before(method).reaches() && crate::lease::takes_device(method);
    let refused = output_schema(method)
        .is_some_and(|plain| mismatch(&plain, &Value::Null).is_none() && mismatch(&plain, &json!({"unparked": true})).is_some());
    if !(unparks && refused) {
        return schema;
    }
    let mut alternatives = match schema.get("anyOf") {
        Some(Value::Array(alternatives)) => alternatives.clone(),
        _ => vec![schema],
    };
    alternatives.push(parse("{unparked: boolean, warning?: string}").expect("a schema"));
    json!({"anyOf": alternatives})
}

/// The schema of the shared type an [`output_schema_with_refs`] names, its own shared types left as
/// references too.
pub fn output_def(name: &str) -> Option<Value> {
    Some(parse_with(def(name).ok()?, true).unwrap_or_else(|e| panic!("DEFS[{name}]: {e}")))
}

/// Parses a type written in the grammar above into a schema.
fn parse(spec: &str) -> Result<Value, String> {
    parse_with(spec, false)
}

/// [`parse`], a shared type written as a reference to it when `refs`.
fn parse_with(spec: &str, refs: bool) -> Result<Value, String> {
    let mut p = Parser { s: spec.as_bytes(), at: 0, refs };
    let schema = p.union()?;
    p.space();
    if p.at != p.s.len() {
        return Err(format!("unexpected `{}`", &spec[p.at..]));
    }
    Ok(schema)
}

fn def(name: &str) -> Result<&'static str, String> {
    DEFS.iter().find(|(n, _)| *n == name).map(|(_, d)| *d).ok_or_else(|| format!("no shared type `@{name}`"))
}

struct Parser<'a> {
    s: &'a [u8],
    at: usize,
    refs: bool,
}

impl Parser<'_> {
    fn space(&mut self) {
        while self.s.get(self.at).is_some_and(u8::is_ascii_whitespace) {
            self.at += 1;
        }
    }

    fn eat(&mut self, c: u8) -> bool {
        self.space();
        if self.s.get(self.at) == Some(&c) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, c: u8) -> Result<(), String> {
        if self.eat(c) { Ok(()) } else { Err(format!("expected `{}` at {}", c as char, self.at)) }
    }

    fn word(&mut self) -> String {
        self.space();
        let start = self.at;
        while self.s.get(self.at).is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_') {
            self.at += 1;
        }
        String::from_utf8_lossy(&self.s[start..self.at]).into_owned()
    }

    fn quoted(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let start = self.at;
        while self.s.get(self.at).is_some_and(|c| *c != b'"') {
            self.at += 1;
        }
        let text = String::from_utf8_lossy(&self.s[start..self.at]).into_owned();
        self.expect(b'"')?;
        Ok(text)
    }

    fn union(&mut self) -> Result<Value, String> {
        let mut alts = vec![self.single()?];
        while self.eat(b'|') {
            alts.push(self.single()?);
        }
        Ok(join(alts))
    }

    fn single(&mut self) -> Result<Value, String> {
        self.space();
        match self.s.get(self.at) {
            Some(b'"') => Ok(json!({"type": "string", "enum": [self.quoted()?]})),
            Some(b'[') => {
                self.at += 1;
                let items = self.union()?;
                self.expect(b']')?;
                Ok(json!({"type": "array", "items": items}))
            }
            Some(b'{') => {
                self.at += 1;
                self.object()
            }
            Some(b'@') => {
                self.at += 1;
                let name = self.word();
                let spec = def(&name)?;
                if self.refs { Ok(json!({"$ref": format!("#/defs/{name}")})) } else { parse(spec) }
            }
            _ => match self.word().as_str() {
                "any" => Ok(json!({})),
                ty @ ("null" | "string" | "number" | "integer" | "boolean" | "object") => Ok(json!({"type": ty})),
                other => Err(format!("unknown type `{other}` at {}", self.at)),
            },
        }
    }

    /// After `{`: the fields, the spliced shared ones, or `*: T`.
    fn object(&mut self) -> Result<Value, String> {
        if self.eat(b'*') {
            self.expect(b':')?;
            let values = self.union()?;
            self.expect(b'}')?;
            return Ok(json!({"type": "object", "additionalProperties": values}));
        }
        let (mut properties, mut required) = (Map::new(), Vec::new());
        self.fields(&mut properties, &mut required)?;
        self.expect(b'}')?;
        let mut schema = json!({"type": "object", "properties": properties});
        if !required.is_empty() {
            schema["required"] = required.into();
        }
        Ok(schema)
    }

    fn fields(&mut self, properties: &mut Map<String, Value>, required: &mut Vec<Value>) -> Result<(), String> {
        loop {
            self.space();
            match self.s.get(self.at) {
                Some(b'}') | None => return Ok(()),
                Some(b'.') => {
                    for _ in 0..3 {
                        self.expect(b'.')?;
                    }
                    self.expect(b'@')?;
                    let mut inner = Parser { s: def(&self.word())?.as_bytes(), at: 0, refs: self.refs };
                    inner.fields(properties, required)?;
                }
                _ => {
                    let name = if self.s.get(self.at) == Some(&b'"') { self.quoted()? } else { self.word() };
                    if name.is_empty() {
                        return Err(format!("expected a field name at {}", self.at));
                    }
                    let optional = self.eat(b'?');
                    self.expect(b':')?;
                    if !optional {
                        required.push(name.clone().into());
                    }
                    properties.insert(name, self.union()?);
                }
            }
            if !self.eat(b',') {
                return Ok(());
            }
        }
    }
}

/// `A | B`: string choices merge into one `enum`, plain types into one `type` list, a nullable
/// schema takes `null` into its `type`; anything else is `anyOf`.
fn join(alts: Vec<Value>) -> Value {
    if alts.len() == 1 {
        return alts.into_iter().next().unwrap_or_default();
    }
    let plain = |v: &Value| v["type"].is_string() && v.as_object().is_some_and(|o| o.len() == 1);
    let choices = |v: &Value| v["type"] == "string" && v["enum"].is_array() && v.as_object().is_some_and(|o| o.len() == 2);
    if alts.iter().all(choices) {
        let all: Vec<Value> = alts.iter().flat_map(|a| a["enum"].as_array().cloned().unwrap_or_default()).collect();
        return json!({"type": "string", "enum": all});
    }
    if alts.iter().all(plain) {
        return json!({"type": alts.iter().map(|a| a["type"].clone()).collect::<Vec<_>>()});
    }
    let null = json!({"type": "null"});
    let rest: Vec<&Value> = alts.iter().filter(|a| **a != null).collect();
    if rest.len() == 1 && rest[0]["type"].is_string() {
        let mut schema = rest[0].clone();
        schema["type"] = json!([rest[0]["type"], "null"]);
        // A string choice that may be null: the null is a value too.
        if let Some(choices) = schema.get_mut("enum").and_then(Value::as_array_mut) {
            choices.push(Value::Null);
        }
        return schema;
    }
    json!({"anyOf": alts})
}

/// Whether `value` satisfies `schema` ([`mismatch`]).
#[cfg(test)]
pub(crate) fn conforms(schema: &Value, value: &Value) -> bool {
    mismatch(schema, value).is_none()
}

/// Where and how `value` doesn't satisfy `schema`, or `None` when it does, for the keywords
/// [`output_schema`] writes (`type`, `enum`, `anyOf`, `properties`, `additionalProperties`,
/// `required`, `items`): what an MCP client checks a result against, and the generated clients'
/// validators in their own language. A key the schema doesn't name is fine.
pub fn mismatch(schema: &Value, value: &Value) -> Option<String> {
    mismatch_at(schema, value, "$")
}

fn mismatch_at(schema: &Value, value: &Value, at: &str) -> Option<String> {
    let shown = || value.to_string().chars().take(80).collect::<String>();
    if let Some(any) = schema.get("anyOf").and_then(Value::as_array) {
        let mut each = Vec::new();
        for alternative in any {
            each.push(mismatch_at(alternative, value, at)?);
        }
        return Some(format!("{at} is none of {} shapes ({})", any.len(), each.join("; ")));
    }
    if let Some(options) = schema.get("enum").and_then(Value::as_array) {
        return (!options.contains(value)).then(|| format!("{at} is {}, not one of {}", shown(), Value::from(options.clone())));
    }
    let is = |kind: &str| match kind {
        "null" => value.is_null(),
        "string" => value.is_string(),
        "number" => value.is_number(),
        // Neither `5.0` nor one past an int64 is: Go decodes neither into one.
        "integer" => value.is_i64(),
        "boolean" => value.is_boolean(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        _ => true,
    };
    let typed = match schema.get("type") {
        Some(Value::String(kind)) => is(kind),
        Some(Value::Array(kinds)) => kinds.iter().filter_map(Value::as_str).any(is),
        _ => true,
    };
    if !typed {
        return Some(format!("{at} is {}, not {}", shown(), schema["type"]));
    }
    if let Some(object) = value.as_object() {
        let required = schema.get("required").and_then(Value::as_array);
        if let Some(key) = required.into_iter().flatten().filter_map(Value::as_str).find(|k| !object.contains_key(*k)) {
            return Some(format!("{at} has no `{key}`"));
        }
        let props = schema.get("properties").and_then(Value::as_object);
        let rest = schema.get("additionalProperties").filter(|s| s.is_object());
        return object.iter().find_map(|(key, value)| mismatch_at(props.and_then(|p| p.get(key)).or(rest)?, value, &format!("{at}.{key}")));
    }
    let items = schema.get("items")?;
    value.as_array()?.iter().enumerate().find_map(|(i, value)| mismatch_at(items, value, &format!("{at}[{i}]")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_method_says_what_it_returns() {
        let missing: Vec<&str> = METHODS.iter().map(|(m, ..)| *m).filter(|m| output_schema(m).is_none()).collect();
        assert!(missing.is_empty(), "add these to OUTPUTS in outputs.rs: {missing:?}");
        for (m, _) in OUTPUTS {
            assert!(METHODS.iter().any(|(name, ..)| name == m), "{m} is not a method");
        }
        assert_eq!(output_schema("nope"), None);
    }

    /// `increase_contrast` and `hardware_keyboard` answer `{on, backend_used}` on both platforms
    /// (#4207): iOS's native answer and Android's adb one each satisfy the published schema.
    #[test]
    fn the_setters_answers_of_both_platforms_satisfy_their_output_schemas() {
        for method in ["increase_contrast", "hardware_keyboard"] {
            let schema = output_schema(method).expect(method);
            for backend in ["native", "stock"] {
                assert!(conforms(&schema, &json!({"on": true, "backend_used": backend})), "{method} {backend}: {schema}");
            }
            assert!(!conforms(&schema, &Value::Null) && !conforms(&schema, &json!({"on": true, "backend_used": "other"})), "{method}");
        }
    }

    #[test]
    fn a_mismatch_says_where_it_is() {
        let schema = parse(r#"{n: integer, f?: number, k?: "a"|"b"|null, l?: [{x: string}], m?: {*: integer}, u?: string|{y: integer}}"#)
            .expect("schema");
        for ok in [json!({"n": 1, "f": 1.5}), json!({"n": i64::MAX, "k": null, "new": []}), json!({"n": -1, "f": 2, "u": {"y": 1}})] {
            assert_eq!(mismatch(&schema, &ok), None, "{ok}");
        }
        for (value, says) in [
            (json!({}), "$ has no `n`"),
            (json!({"n": 5.0}), "$.n is 5.0, not \"integer\""),
            (json!({"n": u64::MAX}), "$.n is 18446744073709551615, not \"integer\""),
            (
                json!({"n": 1, "k": "c"}),
                "$.k is none of 3 shapes ($.k is \"c\", not one of [\"a\"]; $.k is \"c\", not one of [\"b\"]; $.k is \"c\", not \"null\")",
            ),
            (json!({"n": 1, "l": [{"x": "1"}, {}]}), "$.l[1] has no `x`"),
            (json!({"n": 1, "m": {"z": "1"}}), "$.m.z is \"1\", not \"integer\""),
            (
                json!({"n": 1, "u": {"y": 0.5}}),
                "$.u is none of 2 shapes ($.u is {\"y\":0.5}, not \"string\"; $.u.y is 0.5, not \"integer\")",
            ),
        ] {
            assert_eq!(mismatch(&schema, &value).as_deref(), Some(says));
        }
    }

    #[test]
    fn admission_and_pacing_are_described_once_and_boots_schema_stays_small() {
        // Schemas are inlined (no $ref), and `boot` is in every client's tool list (#292): its
        // output is one object, with the admission and pacing written out once and kept shallow.
        let boot = output_schema("boot").expect("boot").to_string();
        assert!(boot.len() < 2000, "boot's output schema is {} bytes", boot.len());
        for shared in ["\"verdict\":{", "\"admissible\":{", "\"steps\":{"] {
            assert_eq!(boot.matches(shared).count(), 1, "{shared} twice in boot's schema: {boot}");
        }
        for m in ["boot_many", "create", "clone"] {
            let s = output_schema(m).expect(m).to_string();
            assert_eq!(s.matches("\"admissible\":{").count(), 1, "{m}");
        }
        assert!(output_schema("admission_check").is_some_and(|s| s.to_string().contains("\"costs\"")));
    }

    /// A routed `logs` result (`{lines, buffers, cleared, backend_used}`) is a shape of its own: the
    /// output schema must name it, or an MCP client checking `structuredContent` rejects it.
    #[test]
    fn logs_describes_the_routed_result_too() {
        let logs = output_schema("logs").expect("logs");
        let routed =
            logs["anyOf"].as_array().expect("alternatives").iter().find(|a| a["properties"].get("backend_used").is_some()).expect("routed");
        for key in ["lines", "buffers", "cleared", "backend_used", "fallback_reason"] {
            assert!(routed["properties"].get(key).is_some(), "{key}");
        }
        let required: Vec<&str> = routed["required"].as_array().expect("required").iter().filter_map(Value::as_str).collect();
        assert_eq!(required, ["lines", "backend_used"]);
        assert!(!required.contains(&"stream_stopped"));
    }

    #[test]
    fn the_grammar_reads_types_objects_unions_and_shared_parts() {
        assert_eq!(parse("null"), Ok(json!({"type": "null"})));
        assert_eq!(parse("[string]"), Ok(json!({"type": "array", "items": {"type": "string"}})));
        assert_eq!(
            parse(r#"{a: integer, b?: string|null, "1s": "x"|"y"}"#),
            Ok(json!({"type": "object", "properties": {
                "a": {"type": "integer"}, "b": {"type": ["string", "null"]}, "1s": {"type": "string", "enum": ["x", "y"]}},
                "required": ["a", "1s"]}))
        );
        assert_eq!(parse("{*: string}"), Ok(json!({"type": "object", "additionalProperties": {"type": "string"}})));
        let rotate = output_schema("rotate").expect("rotate");
        assert_eq!(rotate["type"], "object");
        assert!(rotate.get("required").is_none(), "iOS sets `orientation`, Android `rotation` and `note`");
        let vehicle = output_schema("vehicle").expect("vehicle");
        assert_eq!(vehicle["anyOf"].as_array().map(Vec::len), Some(3));
        let leaks = output_schema("mem_leaks").expect("mem_leaks");
        assert!(leaks["properties"]["pid"].is_object() && leaks["properties"]["leak_count"].is_object());
        assert!(leaks["required"].as_array().is_some_and(|r| r.contains(&json!("pid"))));
        assert_eq!(output_schema("devices").expect("devices")["items"]["properties"]["platform"]["enum"], json!(["ios", "android"]));
        assert_eq!(parse("{a: }").map(|_| ()).map_err(|e| !e.is_empty()), Err(true));
        assert!(parse("wat").is_err() && parse("@nope").is_err() && parse("[string").is_err());
    }

    #[test]
    fn a_shared_type_can_stay_a_reference_and_every_reference_resolves() {
        fn refs(v: &Value, seen: &mut std::collections::BTreeSet<String>) {
            if let Some(name) = v["$ref"].as_str().and_then(|r| r.strip_prefix("#/defs/"))
                && seen.insert(name.to_owned())
            {
                refs(&output_def(name).unwrap_or_else(|| panic!("no shared type `{name}`")), seen);
            }
            match v {
                Value::Object(o) => o.values().for_each(|v| refs(v, seen)),
                Value::Array(a) => a.iter().for_each(|v| refs(v, seen)),
                _ => {}
            }
        }
        let mut seen = std::collections::BTreeSet::new();
        for (method, _) in OUTPUTS {
            refs(&output_schema_with_refs(method).expect(method), &mut seen);
        }
        assert!(seen.contains("device") && seen.contains("rate"), "{seen:?}");
        // A nullable shared type is either of two schemas, not a reference with a `type` beside it.
        let nullable = json!({"anyOf": [{"$ref": "#/defs/rate"}, {"type": "null"}]});
        assert_eq!(parse_with("@rate|null", true), Ok(nullable));
        assert_eq!(output_schema_with_refs("tap"), output_schema("tap"), "no shared type: the same schema");
    }
}
