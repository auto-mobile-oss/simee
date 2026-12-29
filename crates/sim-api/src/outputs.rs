//! What each method returns, as a JSON Schema, for front ends that describe a method's result (the
//! MCP server's output schemas).
//!
//! [`OUTPUTS`] writes each result in a short type grammar, the way [`METHODS`]
//! writes parameters:
//!
//! ```text
//! null | string | number | boolean | object | any     a JSON type (object: any object; any: anything)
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

use serde_json::{Map, Value, json};

use crate::METHODS;

/// Shared types, by name.
const DEFS: &[(&str, &str)] = &[
    (
        "storage_item",
        r#"{platform: "android"|"ios"|null, kind: "device"|"image"|"runtime"|"snapshot"|"recording"|"cache"|null, source: string, id: string,
            name: string, path?: string, bytes?: number, private_bytes?: number, last_used_unix?: number, last_used_from?: "inventory"|"mtime", in_use: boolean|null,
            in_use_by?: [string], depends_on?: string, depends_on_installed?: boolean, used_by?: [string], linked?: [string], kept: boolean,
            created_by?: string, broken?: string, home?: string, reclaimable?: boolean, protected?: string,
            action?: "delete"|"remove_stub"|"recording_delete"|"tooling_cleanup"}"#,
    ),
    (
        "apple_inventory",
        r#"{platform: "ios", developer_dir?: object, xcode_select?: string|null,
            helpers?: [{name: string, path: string|null, version: string|null, for: string, found: boolean}],
            device_sets: [{path: string, sources: [string], exists: boolean, devices?: number, booted?: number, error?: string}],
            items: [{kind: "xcode"|"sim_runtime"|"sim_device"|"ios_golden", id: string, path: string|null, revision?: string|null, bytes?: number,
                last_used_unix?: number, referenced_by: [object], in_use: boolean|null, in_use_by: [string], managed: boolean, note?: string}],
            mismatches: [@sdk_match], totals: {*: {count: number, bytes?: number}}, bytes?: number, errors?: [string]}"#,
    ),
    (
        "apple_check",
        r#"{platform: "ios", updates: number, mismatches: number, matches: [@sdk_match],
            items: [{kind: "xcode"|"sim_runtime", id: string, installed: string|null, status: "up_to_date"|"update"|"ahead"|"unknown",
                newest?: object, channel?: string, reason?: string, fix?: string}], note?: string, published_unknown?: string, errors?: [string],
            xcodes?: [{app: string, version: string|null, license_accepted: boolean|null, first_launch_done: boolean|null, needs_root: boolean|null}]}"#,
    ),
    (
        "sdk_match",
        r#"{xcode: string, sdk?: string, platform?: string|null, sdk_build?: string, runtime?: string|null,
            status: "match"|"substitute"|"missing"|"unknown", installed?: [object], reason?: string, fix?: string,
            served_by?: string, published?: boolean}"#,
    ),
    // fault and fault_state (#165): each value as the device reports it, null where it can't say.
    (
        "fault_state_fields",
        r#"active: [string], doze: boolean|null, idle_state: string|null, battery_saver: boolean|null, data_saver: boolean|null,
            thermal_override: boolean|null, thermal_status: string|null, always_finish_activities: boolean|null,
            storage: {total_bytes: number, free_bytes: number}|null, ballast_bytes: number|null,
            selinux: string|null, data_readonly: boolean|null, memory_pressure_mb: number|null,
            packages: [{package: string, bucket: string|null, bucket_before: string|null, bucket_set: boolean, inactive: boolean|null,
            disabled: boolean|null, hidden: boolean|null, hibernated: boolean|null,
            ops_before: [{op: string, uid: boolean, mode: string}], revoked: [string]}],
            profiles?: [{id: string, description: string, steps: [string], gaps: string, evidence: string, source: string|null}],
            not_reproduced?: [string]"#,
    ),
    ("device", "{...@device_fields}"),
    ("lease", "{owner: string, session?: string, expires_in_s: number, persist: boolean}"),
    (
        "device_fields",
        r#"udid: string, name: string, state: string, runtime_id: string, device_type_id: string, available: boolean,
            platform: "ios"|"android", form_factor: string|null, sub_platform: string|null,
            runner: "stock"|"simee"|null"#,
    ),
    (
        "admission",
        r#"{verdict: "admit"|"hold"|"backoff", reasons: [string], predicted: {subject?: string, devices?: number, admissible?: number,
            costs?: [object], boot_cpu_pct?: number, idle_cpu_pct?: number, boot_memory_bytes?: number, idle_memory_bytes?: number,
            memory_used_pct?: object|null, memory_available_bytes?: object|null, load?: object|null, cpu_idle_pct?: object|null}, host_basis?: string}"#,
    ),
    (
        "scene_fields",
        r#"revision: number, camera: {yaw: number, pitch: number, zoom: number, pan_x: number, pan_y: number, one_to_one: number, lens_mm: number, focus: string|number|object, f_number: number|null},
            devices: {*: {flip: boolean, spin: number, hinge?: number}}, duration_ms: number|null, ease: string|null, views: [string],
            members: [string], layout: string, positions: {*: {x_mm: number, z_mm: number}}, layouts: [string],
            arranged?: [{device: string, x_mm: number, z_mm: number, yaw: number, size_mm: [number]}], arranged_error?: string"#,
    ),
    ("scene", "{...@scene_fields}"),
    (
        "scene_point",
        r#"{device: string, at: [number], on_screen: boolean, scene_revision: number, uv?: [number], x?: number, y?: number,
            screen?: {width: number, height: number, display: "main"|"inner"|"outer"}}"#,
    ),
    ("pacing", "{waited_s?: number, timed_out?: boolean, canceled?: boolean, steps?: [object]}"),
    ("rate", r#"{"1s": number|null, "1m": number|null}"#),
    (
        "usage",
        "{kind?: \"simulator\"|\"emu\"|\"emulator\", id: string, pid?: number, pids: number, cpu_pct: @rate, resident_bytes: number|null,
            footprint_bytes: number|null, guest_ram_resident_bytes?: number|null, disk_read_bytes_per_s: @rate, disk_write_bytes_per_s: @rate, energy_w: @rate|null,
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
            forwards?: [{device: string, port: number, host_port: number|null}]}"#,
    ),
    (
        "link_hint",
        r#"{kind: string, role: string, mechanism?: string,
            peers: [{platform: string, name: string, role: string, form_factor?: string, runtime?: string}]}"#,
    ),
    (
        "perf_record_fields",
        r#"id: string, kind: string, device: string, platform: "ios"|"android", app?: string|null, t0: number, t1: number,
            tool: string, tool_version?: string|null, format: string, bytes: number, path: string, open_with?: string|null,
            summary?: any, dir?: string, artifact?: string"#,
    ),
    ("perf_record", "{...@perf_record_fields}"),
    (
        "mem_artifact_fields",
        r#"id: string, device: string, platform: "ios"|"android", app: string|null, kind: "hprof"|"memgraph"|"mem_report",
            tool: string, format: string, time: number, bytes: number, file: string, path: string, summary?: any,
            evicted?: [string]"#,
    ),
    ("mem_artifact", "{...@mem_artifact_fields}"),
    ("perf_retention", "{raw_h: number, mid_d: number, long_d: number, records_gb: number}"),
    ("prefs_change", r#"store: string, visible: "now"|"after_relaunch", app: "untouched"|"stopped"|"relaunched", note?: string"#),
    ("frame", "{address: string, symbol: string, image?: string, source?: string}"),
    // One method of a `method_trace` window (#723).
    (
        "trace_node",
        "{name: string, signature: string, file: string|null, calls: number, total_ms: number, self_ms: number, cpu_ms: number,
            threads: [string]}",
    ),
    // One WebSocket message or control frame after a `101` (#3202); a payload is a `body`.
    (
        "ws_frame",
        r#"{at_ms: number, dir: "up"|"down", opcode: "text"|"binary"|"ping"|"pong"|"close"|"invalid", size: number, fragments: number,
            compressed?: boolean, close_code?: number, error?: string, payload_dropped?: boolean, body?: @body}"#,
    ),
    ("flow", r#"{started: number, started_ms: number, seq: number, proxy_id: number, method: string, host: string, port: number, outcome: string,
            bytes_up: number, bytes_down: number, millis: number, status?: number, scheme?: string, path?: string, url?: string,
            protocol?: string, request_headers?: [[string]], response_headers?: [[string]], request_body_size?: number,
            response_body_size?: number, content_type?: string, ttfb_ms?: number, request_body?: @body, response_body?: @body,
            inspect?: "decrypted"|"plain"|"pinned"|"passthrough", inspect_note?: string, mocked?: string, breakpoint?: string, replay_of?: number,
            pid?: number, process?: string, bundle_id?: string, client_port?: number,
            ws_frames?: [@ws_frame], ws_dropped?: number, ws_open?: boolean, ws_next?: number}"#),
    // A request or response body HTTPS inspection kept (#182): `data` is UTF-8 text or base64.
    ("body", r#"{content_type?: string, size: number, truncated: boolean, encoding: "utf8"|"base64", data: string, decoded?: string}"#),
    (
        "record",
        "{id: string, kind: string, device: string, platform: string, app: string|null, t0: number, t1: number, tool: string,
            tool_version: string|null, format: string, bytes: number, path: string, file: string, open_with: string|null,
            summary: object}",
    ),
    (
        "mem",
        "pid: number, process?: string, package?: string|null, identifier?: string, path?: string, physical_footprint_bytes?: number|null,
            physical_footprint_peak_bytes?: number|null, warnings?: [string], raw?: string",
    ),
    (
        "shape",
        "{bundle_id?: string, offline: boolean, latency_ms: number, down_kbps: number, up_kbps: number, loss_pct: number, port_base: number,
            port_count: number, rules: [{pattern: string, offline: boolean|null, latency_ms: number|null, down_kbps: number|null,
            up_kbps: number|null, loss_pct: number|null}]}",
    ),
    ("net_fail", r#"{kind: "refused"|"dns", host?: string, limit?: number, duration_s?: number, hits: number, ended: boolean}"#),
    (
        "stream",
        r#"stream_id: string, device: string, name: string, platform: string, whip_url: string, whip_resource: string|null,
            state: "starting"|"running"|"ended", reason?: string, input: boolean, input_note?: string, lease_ttl_s: number, lease_expires_in_s: number,
            stages: [{stage: string, ms: number}], stats: {encoded: number, sent: number, heartbeats: number, keyframes: number,
            bytes: number, fps: number|null, bitrate_bps: number|null, bitrate_estimate_bps: number|null, pli: number, fir: number,
            input_events: number, input_errors: number, last_input_error?: string}"#,
    ),
    (
        "take",
        r#"id: string, device: string, name: string, dir?: string, elsewhere?: boolean, state: "recording"|"finalizing"|"complete"|"partial", t_ns: number, keep: boolean,
            shared_encoder: boolean, video: object|null, span: {t0_ns: number, t1_ns: number}, markers: number, lease_s?: number|null,
            lease_expires_in_s?: number, warnings: [string], error?: string"#,
    ),
    (
        "visual_profile",
        "{platform: string, width: number, height: number, density: number, text_size: number|null, theme: string|null}",
    ),
    (
        "recording_summary",
        r#"{id: string, device: string, name: string, platform: "ios"|"android"|null, state: string, origin: object, keep: boolean, label: string|null,
            started_unix_ms: number, span: {t0_ns: number, t1_ns: number}, video: object|null, markers: number, warnings: [string]}"#,
    ),
    (
        "finding",
        r#"{x: number, y: number, width: number, height: number, kind: "text"|"large_text"|"component", foreground: string,
            background: string, ratio: number, required: number}"#,
    ),
    (
        "load",
        "cpu_s?: number, background_cpu_s?: number, procs?: number, cpu_pct?: number|null, background_cpu_pct?: number|null,
            foreground_cpu_pct?: number|null",
    ),
    // `settle {ready: "ui"}` (#2485); `boot {ready: "ui"}` adds the same fields, left out of its
    // schema for the core tools/list's size budget (its description says so).
    (
        "ui_ready",
        r#"ui_ready?: boolean, ui_error?: string, ui_s?: number, backend_used?: "native"|"stock", fallback_reason?: string"#,
    ),
    ("reading", "{property: string, id: string, area_id: number, status: string, value: any}"),
    ("parked", "{...@parked_fields}"),
    // An iOS golden as `golden_ensure` and `golden_list` return it (#1100).
    (
        "golden",
        "{udid: string, name: string, device_type: string, runtime: string, runtime_build: string, xcode: string|null, created_unix: number,
            set: string|null, profile?: string|null, valid: boolean, stale_reason: string|null}",
    ),
    (
        "parked_fields",
        "device: string, stopped?: number, procs?: number, passes?: number, gone?: number, frozen?: boolean, stop_ms: number, errors?: [string],
            note?: string",
    ),
];

/// (method, what a successful call returns). `null` is a call with nothing to report.
pub const OUTPUTS: &[(&str, &str)] = &[
    (
        "help",
        "[{method: string, params: string, doc: string, platforms: [string], physical?: {supported: boolean, reason?: string}}]
            | [{code: string, class: string, retryable: boolean, same_device: boolean, meaning: string}]",
    ),
    (
        "identity",
        "{version: string, build: string, exe: string|null, env: string, app: string, state_dir: string|null,
            directories: [{name: string, path: string|null, set_by: string}]}",
    ),
    (
        "devtools",
        "{host: {pid: number, age_ms: number, version?: number}, panels?: [{id: string, name: string, summary: string, published: boolean}], panel?: string, snapshot?: object}",
    ),
    (
        "doctor",
        r#"{os: "mac_os"|"linux"|"windows", arch: string, chip: object, macos: object, xcode: object, hypervisor: object, health: object|null,
            encoder: {h264: boolean, encoder: string|null, reason: string|null},
            features: [{id: string, name: string, platform: string, on: boolean, reason: string}], floors: [object],
            findings: [{area: string, id: string, status: "ok"|"info"|"warn"|"fail", finding: string,
                fix: {kind: "command", command: string} | {kind: "method", method: string, params: object} | {kind: "doc", doc: string}|null}],
            directories: [{name: string, path: string|null, set_by: string}],
            volumes: [{uses: ["avd"|"sdk"|"state"|"cache"], path: string, kind: string|null, network: boolean|null, free_bytes: number|null,
                clones: boolean|null, holes: boolean|null, punch: boolean|null, locks: "work"|"refused"|"shared"|null, sockets: boolean|null,
                exec: boolean|null, modes: boolean|null, case_sensitive: boolean|null, rename: boolean|null, fsync: boolean|null,
                write_bytes_per_s: number|null, largest_device: {name: string, bytes: number}|null, problem: string|null}],
            summary: {ok: number, info: number, warn: number, fail: number, ready: boolean, platform: "android"|"ios"|"all"}}"#,
    ),
    (
        "host",
        r#"{snapshot: object, averages: [object], load_trend: string, load1: {now: number, judged: number}|null, cpu_idle_pct: {now: number, judged: number}|null, thermal_state: string|null, thresholds: object,
            verdict: {verdict: "admit"|"hold"|"backoff", reason: string, reasons: [string], load_limit: number|null}, reasons: [string],
            hogs: [{process: string, pid: number, cpu_pct?: number, respawns_per_min: number, since: number, hint?: string}],
            hogs_unavailable?: string, hogs_note?: string, history_note?: string}"#,
    ),
    (
        "devices_usage",
        "{available: boolean, reason?: string, samples: number, window_s: @rate, devices: [@usage], simee: @usage, host: object}",
    ),
    (
        "memory_sample",
        "{available: boolean, reason?: string, devices: [{udid: string, footprint_bytes: number, processes: number}], host_bytes: number}",
    ),
    (
        "form_factors",
        "[{form_factor: string, platform: string, supported: boolean, sub_platform?: string|null, label?: string,
            inputs?: [{input: string, label: string}], profile?: @profile, reason?: string}]",
    ),
    (
        "devices",
        "[{...@device_fields, lease?: @lease|null, links?: [object], displays?: [{name: string, kind: string, width: number|null, height: number|null, scale: number|null, on: boolean}], parked?: boolean, parked_since?: string|null,
            remote?: boolean, boot_blocker?: string, golden?: {runtime: string, runtime_build: string, xcode: string|null, created_unix: number}}]",
    ),
    ("runtimes", "[{identifier: string, name: string, version: string, build: string, available: boolean, platform: string, availability_error?: string, availability_fix?: string, supported_device_types?: [string]}]"),
    // `missing`: the platforms that could not be listed (#5902).
    (
        "devices_partial",
        "{devices: [{...@device_fields, lease?: @lease|null, links?: [object], displays?: [{name: string, kind: string, width: number|null, height: number|null, scale: number|null, on: boolean}], parked?: boolean, parked_since?: string|null,
            remote?: boolean, boot_blocker?: string, golden?: {runtime: string, runtime_build: string, xcode: string|null, created_unix: number}}], missing: [{platform: \"ios\"|\"android\", error: string}]}",
    ),
    ("runtimes_partial", "{runtimes: [{identifier: string, name: string, version: string, build: string, available: boolean, platform: string, availability_error?: string, availability_fix?: string, supported_device_types?: [string]}], missing: [{platform: \"ios\"|\"android\", error: string}]}"),
    (
        "tooling_inventory",
        r#"@apple_inventory | {platform: "android", sdk_root: string|null, renderer_lib64: string|null, renderer_override_error: string|null,
            renderer_source: {selected: "prebuilt"|"fork"|"override"|null, preference: "prebuilt"|"fork", reason: string|null, skipped: [string], installed: {prebuilt: boolean, fork: [string]}, fork_pin: string|null}|null, avd_homes: [{path: string, sources: [string], exists: boolean}], avd_home_warnings: [string],
            running: [{serial: string, avd: string, pid: number, emulator: "simee"|"stock"}],
            items: [{kind: "system_image"|"renderer"|"ffmpeg"|"sdk_emulator"|"platform_tools"|"downloads"|"avd"|"orphan_avd_dir"|"golden",
                id: string, path: string, revision?: string, bytes?: number, last_used_unix?: number, referenced_by: [object],
                in_use: boolean|null, in_use_by: [string], installed_by?: "simee"|"sdkmanager", managed: boolean, note?: string,
                home?: string, image?: string|null, found?: boolean, usable?: boolean, origin?: "env"|"path", encoders?: {"libvpx-vp9": boolean, audio: string|null}, loaded?: boolean, image_installed?: boolean|null, empty?: boolean,
                entries?: number, partial?: [string], staged?: [string]}],
            totals: {*: {count: number, bytes?: number}}, bytes?: number, note?: string, apple?: object}"#,
    ),
    (
        "tooling_sdk",
        r#"{setting: {path: string, exists: boolean}|null, sdk_root: string|null, source: string, warnings: [string],
            state_file: string, unreadable?: string, changed?: boolean, note?: string}"#,
    ),
    (
        "tooling_install",
        r#"{platform: "android", method: string, done: number, needs_confirmation: boolean, results: [object], note?: string, policy_note?: string}"#,
    ),
    (
        "tooling_images",
        r#"{platform: "android", method: "tooling_images", action: "list"|"install"|"remove", abi?: string,
            images?: [{name: string|null, package: string, api: string|null, tag: string|null, abi: string|null, revision?: string, bytes?: number,
                path?: string, in_use: boolean|null, used_by: [string]}],
            project?: {file: string, images: [{name: string, package?: string, installed?: boolean, error?: string}]}, project_error?: string,
            dry_run?: boolean, executed?: boolean, status?: "replanned", plan_token?: string, from_project?: boolean, done?: number,
            freed_bytes?: number, needs_confirmation?: boolean, needs_license?: boolean, next?: string, note?: string, license_note?: string,
            policy_note?: string,
            results?: [{image: string, id: string, status: string, reason?: string, path?: string, bytes?: number, freed_bytes?: number}]}"#,
    ),
    (
        "tooling_stage",
        r#"{platform: "android", method: string, done: number, needs_confirmation: boolean, results: [object], note?: string, policy_note?: string, note_emulator?: string}"#,
    ),
    (
        "tooling_apply",
        r#"{platform: "android", method: string, done: number, needs_confirmation: boolean, results: [object], note?: string, policy_note?: string, note_emulator?: string}"#,
    ),
    (
        "tooling_rollback",
        r#"{platform: "android", method: string, done: number, needs_confirmation: boolean, results: [object], note?: string, policy_note?: string, note_emulator?: string}"#,
    ),
    (
        "storage",
        r#"{items: [@storage_item], totals: {*: {count: number, bytes: number, private_bytes: number, reclaimable_bytes: number}}, bytes: number, private_bytes: number, reclaimable_bytes: number,
            suggestions: [{title: string, rule: object, count: number, bytes: number}], note: string, notes: [string], now_unix: number,
            runtime_advice?: [{kind: string, title: string, bytes?: number, mounted_bytes?: number, estimate: boolean, overlaps?: string, ids: [string], how: string}]}"#,
    ),
    (
        "reclaim",
        r#"{dry_run: boolean, rule: object, plan_token: string, selected: [@storage_item],
            kept: [{id: string, name: string, kind: string|null, platform: string|null, bytes: number|null, why: string}],
            count: number, reclaimable_bytes: number, note: string, notes: [string], unknown?: [string], next?: string,
            status?: "replanned", executed?: boolean, needs_confirmation?: boolean, done?: number, freed_bytes?: number,
            results?: [{id: string, kind: string|null, platform: string|null, action: "delete"|"remove_stub"|"recording_delete"|"tooling_cleanup",
                status: string, reason?: string, freed_bytes?: number}]}"#,
    ),
    ("storage_mark", r#"{changed: boolean, marks: {*: {kept?: boolean, created_by?: string}}, path: string}"#),
    (
        "tooling_cleanup",
        r#"{platform: "android", method: string, dry_run: boolean, executed?: boolean, status?: "replanned", plan_token: string,
            candidates: [{step: "compact"|"delete", kind: "system_image"|"renderer"|"golden"|"orphan_avd_dir"|"avd"|"staged"|"previous"|"partial_download",
                id: string, path: string, bytes?: number, reason: string, device: boolean, policy_id: string, last_used_unix?: number, home?: string}],
            kept: [{kind: string, id: string, path: string, why: string}], avd_homes: [object], avd_home_warnings: [string],
            reclaimable_bytes: number, compactable_bytes: number, device_bytes: number,
            next?: string, done?: number, already_done?: number, new_since_plan?: [string], freed_bytes?: number, needs_confirmation?: boolean,
            results?: [{id: string, kind: string, step: string, path: string, status: string, reason?: string, freed_bytes?: number}],
            note?: string, policy_note?: string}"#,
    ),
    (
        "tooling_check",
        r#"@apple_check | {platform: "android", checked_at: number, host?: string, channel?: string, offline?: boolean, stale: boolean, stale_reason?: string,
            updates: number, manifests?: [{url: string, age_secs: number|null}], errors?: [string],
            items: [{kind: "system_image"|"platform_tools"|"renderer", id: string, installed: string|null, installed_by?: "simee"|"sdkmanager",
                status: "up_to_date"|"update"|"ahead"|"unknown", channel: string, channel_from: "install"|"setting", pinned: boolean,
                newest?: {revision: string, channel: string, archive_bytes: number}, license?: string, reason?: string, note?: string}],
            note?: string, apple?: object}"#,
    ),
    (
        "tooling_policy",
        r#"{policy: {download: "ask"|"auto"|"never", apply: "ask"|"auto"|"never", delete: "ask"|"auto"|"never", window: string|null},
            effective: {download: string, apply: string, delete: string},
            lock: {path: string, exists: boolean, packages: number|null, error?: string,
                drift?: [{id: string, locked: string, installed: string|null, kind: "missing"|"different"|"unknown"}]},
            pins: [string], state_file: string, state_error?: string, window_error?: string, note?: string, notes?: [string]}"#,
    ),
    ("tooling_pin", "{pins: [string], item?: string, pinned?: boolean, changed?: boolean}"),
    (
        "tooling_setup_plan",
        r#"{platform: "ios"|"android", host?: {os: string, arch: string, abi: string},
            whpx?: {state: "enabled"|"restart_pending"|"feature_off"|"firmware_off", reason: string}|null,
            prompts?: number, consent?: string, note?: string, detected?: {helpers: [{name: string, path: string|null, version: string|null, for: string, found: boolean}],
                xcodes: [object], xcode_select: string|null, homebrew_ask: boolean},
            target?: {app: string, installed: boolean, why: string}|null,
            steps: [{id: string, what: string, command: string, sudo?: boolean, installs?: [string], accepts?: string|null,
                elevated?: boolean, action?: object}],
            licenses?: [{name: string, covers: string, license_id: string|null, step: string}],
            plan_token: string, notes: [string], blocked?: string, next?: string}"#,
    ),
    (
        "tooling_xcode",
        r#"{pin: {dir: string, exists: boolean, simulator_kit: boolean, version: string|null}|null,
            in_use: {dir: string, source: string, reason: string}|{error: string}, state_file: string,
            installed: [{dir: string, version: string|null, simulator_kit: boolean}], changed?: boolean, note?: string}
            | {installed: [{dir: string, app: string|null, version: string|null, in_use: boolean, removable: boolean,
              blocked_by: [{why: string, reason: string}]}], source: string, limit: number, origin?: string,
              available?: [{name: string, version: string, build: string, date: string|null, prerelease: boolean,
              requires_macos: string|null, download: string|null, installed: boolean}], available_error?: string, unreadable_pins?: [string]}
            | {removed: boolean, dry_run?: boolean, app: string, version: string|null, trashed_to?: string}
            | {prepare: "plan", app: string, version: string|null, build: string|null, why: string,
              license: {name: string, license_id: string|null, accepted: boolean|null, text: string}, first_launch_done: boolean|null,
              needs_root: boolean|null, can_sudo: boolean|null, steps: [object], script: string, accept_flag: string, next: string}"#,
    ),
    (
        "tooling_setup",
        r#"{platform: "ios"|"android", executed: boolean, plan_token: string,
            status?: "replanned"|"complete"|"needs_restart"|"needs_license"|"needs_admin"|"declined"|"failed"|"cancelled", note?: string,
            results?: [{command: string, status: "done"|"already_done"|"needs_terminal"|"needs_sign_in"|"needs_restart"|"needs_license"|"needs_admin"|"declined"|"failed"|"cancelled"|"not_run",
                id?: string, reason?: string, exit?: string, output_tail?: string}],
            done?: number, complete?: boolean, stopped?: string, log?: string,
            needs_admin?: {script: string, run: string, xcode: string, license: {name: string, license_id: string|null}},
            licenses_accepted?: [{name: string, license_id: string|null, xcode: string, version: string|null, build: string|null, accepted_at: number}],
            detected?: object, target?: object|null, steps?: [object], licenses?: [object], notes?: [string], blocked?: string, next?: string}"#,
    ),
    (
        "device_types",
        "[{identifier: string, name: string, model: string, product_family: string, screen_width: number, screen_height: number,
            screen_scale: number, platform: string, form_factor: string|null, families?: [string]}]",
    ),
    ("create", "{...@device_fields, admission?: @admission, backend_used?: string, fallback_reason?: string, device_picked?: string, system_image_picked?: string}"),
    ("delete", "null"),
    (
        "boot",
        "{device?: string, boot_s?: number, was_booted?: boolean, profile?: object, settled?: boolean, settle_s?: number,
            settle_error?: string, waited_s?: number, ...@load, admission?: @admission, pacing?: @pacing}",
    ),
    (
        "boot_many",
        "{concurrency: number, concurrency_why?: string, all_s: number, failed: number, unsettled: number, canceled?: boolean,
            devices: [{device: string, error?: string, boot_s?: number, started_s?: number, done_s?: number, console_port?: number,
            serial?: string, settled?: boolean, settle_s?: number, settle_error?: string, parked?: @parked, park_error?: string}],
            parked?: number, cloned?: [{device: string, name: string, clone_s: number}], admission?: @admission, pacing?: @pacing}",
    ),
    (
        "golden_ensure",
        "{golden: @golden, built: boolean, build_s?: number, boot?: object, replaced?: {udid: string, runtime_build: string, why: string}}",
    ),
    ("golden_list", "[@golden]"),
    ("park", "{...@parked_fields, settle_check_s?: number}"),
    (
        "unpark",
        "{device: string, parked: boolean, continued?: number, recovered?: number, gone?: number, skipped?: number, cont_ms: number,
            parked_s: number|null, ready_ms: number|null, ready?: boolean, answer_ms?: number, ready_error?: string, stale_record?: boolean,
            frozen_ms?: number|null, clock_stepped_ms?: number, clock_error?: string, errors?: [string]}",
    ),
    ("admission_check", "@admission"),
    (
        "farm_status",
        r#"{ceiling: number|null, limits: [{scope: string, used: number, limit: number, remaining: number}], running: number,
            devices: [object], queue: [{position: number, pid: number, method: string,
            subject: string, devices: [string], state: "waiting"|"booting", waited_s: number, booting_s?: number}],
            headroom: [{platform: string, form_factor: string, admissible: number, booted: number|null, held: number|null,
            reusable: number|null, verdict: "admit"|"hold"|"backoff",
            reasons: [string]}], dir: string|null, recordings: {dir: string, recordings: number, bytes: number,
            kept_bytes: number, quota: number, backlog: {recordings: number, bytes: number, ceiling: number}}|null,
            sleep_hold: {setting: "auto"|"never", held: boolean, since?: number, pid?: number, error?: string}|null}"#,
    ),
    (
        "ready",
        "{ready: boolean, reasons: [string],
            capacity: {ios: {free: number|null, max: number|null}, android: {free: number|null, max: number|null}}}",
    ),
    ("farm_ceiling", "{ceiling: number|null, android: number|null, ios: number|null, android_vcpus: number|null, android_boots: number|null, ios_boots: number|null, by_form_factor: {*: number}, sleep_hold: string}"),
    (
        "device_lease",
        "{device: string, action: string, held: boolean, holder?: {owner: string, expires_in_s: number, persist: boolean}|null,
            previous?: {owner: string, expires_in_s: number, persist: boolean}|null, released?: boolean, observers?: number, observing?: boolean,
            restored?: [{device: string, restored: [string], unfollowed: boolean, error?: string, diverged?: number}]}",
    ),
    (
        "journal",
        "{device: string, holder: string|null, count: number, dirty: boolean, journaled: [string], not_journaled: [string], entries: [{seq: number, owner: string, kind: string, key: string, method: string, backend_used: string|null, state: string, prior: object, applied: object}]}",
    ),
    (
        "journal_revert",
        "{device: string, reverted: number, steps: [{seq: number, kind: string, key: string, outcome: \"reverted\"|\"diverged\"|\"revert_failed\", backend_used: string|null, error?: string}]}",
    ),
    ("scene_get", "@scene"),
    ("scene_set", "{...@scene_fields, fold?: object, fold_error?: string}"),
    (
        "scene_describe",
        r#"{device: string|null, platform: "ios"|"android", scene_revision: number,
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
        "{width: number, height: number, png?: string, path?: string, device: string|null, body: string, frame: boolean, frame_error?: string, renderer: string, renderer_note?: string, handed_off?: string, scene_revision: number, progress?: number}",
    ),
    (
        "scene_play",
        r#"{state?: "planned"|"finished"|"stopped", name?: string, steps?: number, calls?: number, played?: number, total_ms?: number,
            devices?: [string], timeline?: [{at_ms: number, step: number, set: object}], running?: boolean, done?: number,
            stopping?: boolean, stopped?: boolean}"#,
    ),
    (
        "scene_record",
        r#"{state?: "planned"|"finished"|"stopped", device?: string, name?: string, steps?: number, frames?: number, rendered?: number,
            fps?: number, width?: number, height?: number, duration_ms?: number, renderer?: "software"|"gpu", renderer_note?: string, handed_off?: string, source?: "synthetic"|"live"|"recording",
            path?: string, bytes?: number, frames_dir?: string, encoder?: boolean, warnings?: [string], running?: boolean, done?: number,
            stopping?: boolean, stopped?: boolean}"#,
    ),
    ("scene_locate", "@scene_point"),
    ("scene_tap", "@scene_point"),
    ("settle", "{settle_s: number, ...@load, ...@ui_ready}"),
    ("profile", "{name: string, failed: [string], disabled?: number, already?: number, not_loaded?: [string], enabled?: number, posters_stopped?: number}"),
    (
        "clone",
        "{...@device_fields, admission?: @admission, backend_used?: string, fallback_reason?: string, relocated?: {files: number, links: number, checkpointed: number, verified: number,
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
            parts: [{kind: string, path: string, layout: string, name?: string, files: number, bytes: number}], summary: object,
            identity: object, secrets: [object], dropped: [string], left_out?: [string]}",
    ),
    (
        "app_import",
        "{device: string, bundle_id: string, from: string, applied: [string], skipped: [string], installed: boolean, uid?: number,
            exported_from: string, version?: string|null, build?: string|null}",
    ),
    (
        "relocate",
        "{device: string, from: string, to: string, files: number, bytes: number, needs_bytes: number, free_bytes?: number, clones: boolean,
            keeps_holes: boolean, resumes: boolean, plan_token: string, dry_run: boolean, executed: boolean, blocked?: string, next?: string,
            copied?: \"reflink\"|\"sparse copy\"|\"copy\", note?: string, udid?: string, previous_udid?: string,
            relocated?: {files: number, links: number, checkpointed: number, verified: number, relocate_s: number, checkpoint_failed?: [string], reindexed?: [string]},
            repathed?: {files: number, links: number, dropped: number, left: [string]}, backend_used?: string, fallback_reason?: string}",
    ),
    ("rename", "{device: string, name: string, previous: string, note?: string}"),
    ("shutdown_all", "{devices: [{udid: string, name: string, platform: \"android\"|\"ios\", state: \"stopped\"|\"left\"|\"stopping\"|\"failed\", ms?: number, synced?: boolean, sync_error?: string, reason?: string, writing?: boolean, error?: string}], stopped: number, left: number, stopping: number, failed: number, within_s: number, ok: boolean}"),
    ("shutdown", "null | {already?: boolean, synced?: boolean, sync_error?: string, swept?: number, killed?: number, backend_used?: string, fallback_reason?: string}"),
    ("erase", "null"),
    (
        "reset",
        "{action: string, device: string, clean?: boolean, uninstalled?: [string], cleared?: [string], missing?: [string], files_removed?: [string]|null, files?: number|null, files_error?: string, files_ms?: number,
            settings_put?: number, settings_deleted?: number, ignored?: [string], kept?: [string], kept_rows?: [string], failed?: [{step: string, target: string, error: string}],
            read_ms?: number, apps_ms?: number, settings_ms?: number, reset_ms?: number, settings_path?: string, apps?: number,
            settings_rows?: number, record?: string, capture_ms?: number, captured_unix?: number, at_baseline?: boolean,
            plan?: object, forgot?: boolean, default_action?: boolean, apply_with?: string}",
    ),
    (
        "device_snapshot",
        "{action: string, device: string, name?: string, kind?: string, os?: string, time_ms?: number, foreground?: string|null,
            apps?: [string], settings_rows?: number, bytes?: number, dir?: string, failed?: [object], capture_ms?: number, settings_path?: string,
            count?: number, total_bytes?: number, snapshots?: [{name: string, kind?: string, os?: string, time_ms?: number,
            foreground?: string|null, apps?: [string], settings_rows?: number, bytes: number, error?: string}], deleted?: boolean, clean?: boolean,
            settings_put?: number, settings_deleted?: number, added?: [string], missing?: [string], ignored?: [string],
            kept_rows?: [string], restore_ms?: number}",
    ),
    ("link", "{link: @link}"),
    ("unlink", "{unlinked: [string], teardown: [{id: string, watch?: string, shut_down?: boolean, error?: string}]}"),
    ("links", "[@link]"),
    ("link_status", "{link: @link, checks: [{name: string, ok: boolean, detail: string}]}"),
    (
        "perf_series",
        r#"{device: string, from: number, to: number, series: [{metric: string, unit: string|null, tier: "raw"|"mid"|"long",
            step_ms: number, raw: boolean, points: [{t: number, min: number, max: number, mean: number, p95: number,
            count: number}]}], records: [@perf_record], note?: string}"#,
    ),
    (
        "perf_watch",
        "{device: string, cursor: string, samples: [{t: number, values: object}], more?: boolean, missed_possible?: boolean, note?: string}",
    ),
    (
        "perf_metrics",
        r#"{root: string, devices: [{device: string, records: number, metrics: [{metric: string, unit: string|null,
            tiers: [{tier: "raw"|"mid"|"long", from: number, to: number, points: number}]}]}], retention: @perf_retention, note?: string}"#,
    ),
    ("perf_records", "{records: [@perf_record], note?: string}"),
    ("perf_record", "@perf_record"),
    ("perf_record_open", "{id: string, artifact: string, open_with: string|null, commands: [[string]], note: string|null}"),
    ("perf_record_delete", "{deleted: string, bytes: number}"),
    (
        "perf_record_query",
        "{id: string, query: \"top\"|\"tree\"|\"hangs\"|\"window\"|\"frames\", device: string, source?: \"perfetto\"|\"xctrace\", basis?: string, \
         unit?: \"samples\"|\"nanos\", total_weight?: number, samples?: number, functions?: [{function: string, self_weight: number, self_pct: number, \
         total_weight: number, total_pct: number, self_ms?: number}], roots?: [object], hangs?: any, top?: [object], omitted?: number, \
         frames?: number, late?: number, late_reasons?: [{reason: string, frames: number}], worst?: [object], frame_timeline?: object, gc?: object, \
         truncated?: {events: number, note?: string}, unavailable?: string}",
    ),
    ("perf_record_compare", "{id: string, other: string, query: \"compare\", device: string, a: object, b: object, changes: [{function: string, a_pct: number, b_pct: number, delta_pct: number, a_ms?: number, b_ms?: number}], omitted: number, truncated?: object}"),
    // #686: the memory tools' kept dumps and reports.
    ("mem_artifacts", "{artifacts: [@mem_artifact], total_bytes: number, budget_bytes: number}"),
    ("mem_artifact", "{...@mem_artifact_fields, size?: number, truncated?: boolean, text?: string, base64?: string, note?: string}"),
    ("mem_artifact_delete", "{deleted: string, bytes: number}"),
    (
        "perf_retention",
        "{root: string, retention: @perf_retention, changed: boolean, pruned?: {segments: number, segment_bytes: number, records: number, record_bytes: number}}",
    ),
    // #670: a check's report, a saved baseline, and the list of them.
    (
        "perf_check",
        r#"{verdict: "pass"|"fail"|"not_evaluated", passed: boolean, fail_on: "error"|"warning"|"never",
            counts: {pass: number, warn: number, fail: number, not_evaluated: number},
            results: [{rule: string, metric: string, stat: string, op: "<="|"<"|">="|">", severity: "warning"|"error",
                unit: string|null, value: number|null, limit: number|null, baseline: number|null, delta: number|null,
                delta_pct: number|null, noise: number|null, score: number|null, samples: number, exact: boolean,
                verdict: "pass"|"warn"|"fail"|"not_evaluated", reason: string|null}],
            device: string, app: string|null, platform: "ios"|"android", form_factor: string|null, from: number, to: number,
            baseline: object|null, host_load: number|null, host_load_source: "window"|"now", max_host_load: number,
            host_loaded: boolean, notes: [string], record: object|null,
            record_error?: string}"#,
    ),
    (
        "perf_baseline",
        r#"{name: string, device: string, app?: string, from: number, to: number, created: number, updated: number,
            expires: number, expired: boolean, runs: number, weight: number, host_load: number|null,
            metrics: {*: {unit?: string, samples: number, exact?: boolean, stats: {*: number}, spread: {*: number}}}, merged?: boolean,
            replaced?: boolean, notes?: [string]}"#,
    ),
    (
        "perf_baselines",
        r#"{baselines: [{name: string, device: string, app: string|null, from: number, to: number, created: number, updated: number,
            expires: number, expired: boolean, runs: number, metrics: [string]}]} | {name: string, device: string, metrics: object}"#,
    ),
    (
        "trace_start",
        r#"{trace_id: string, device: string, platform: "ios"|"android", app: string|null, state: string, started_ms: number|null,
            max_s: number, buffer_mb?: number, template?: string, categories?: [string], backend_used: string, fallback_reason?: string}"#,
    ),
    ("trace_stop", "@perf_record"),
    ("trace", "{...@perf_record_fields, backend_used?: string, fallback_reason?: string}"),
    (
        "traces",
        r#"{traces: [{trace_id: string, device: string, platform: "ios"|"android", app: string|null, state: string,
            started_ms: number|null, max_s: number, buffer_mb?: number, template?: string, categories?: [string], backend_used: string}]}"#,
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
        "{width: number, height: number, captured_ns?: number, png?: string, jpeg?: string, hash?: string, path?: string, format?: string, image_width?: number, image_height?: number, crop?: {requested: object, shown: object, clipped: boolean, pixels: object, screen: {width: number, height: number}, scale: number, element?: object}, backend_used?: string, fallback_reason?: string}",
    ),
    (
        "thumbnail",
        "{device: string, platform: string, refreshed: boolean, running: boolean, captured_ms: number|null, label: string, age_ms?: number, width?: number, \
         height?: number, png?: string, path?: string, refresh_error?: string}",
    ),
    (
        "wait_idle",
        r#"{waited_ms: number, frames?: number, first_frame_ms?: number|null, ignored?: [string], width?: number, height?: number, png?: string, path?: string,
            backend_used?: "native"|"stock", fallback_reason?: string, bundle_id?: string, polls?: number, criterion?: string}"#,
    ),
    (
        "frames",
        "{device: string, platform: string, source: string, fps: number, frames: number, window_s: number, interval_p50_ms: number|null, \
            interval_p95_ms: number|null, interval_p99_ms: number|null, long: number, jank: string, idle_s: number, idle: boolean, \
            vsync_hz: number, total: number, since_s: number}",
    ),
    (
        "signposts",
        "{device: string, platform: string, on: boolean, via?: string, filters?: object, predicate?: string, started_ms?: number, duration_ms?: number, lines?: number, \
            signposts?: number, intervals?: number, listed?: [object], kinds?: [object], open?: number|[object], unpaired_ends?: number, events?: number, dropped?: object, \
            long_lines?: number, series?: {written: number, refused: number, error: string|null}, stream_ended?: boolean, record?: string|null, trace_file?: string|null, \
            limits?: [string], backend_used?: string, fallback_reason?: string}",
    ),
    (
        "frame_stats",
        "{device: string, platform: string, source: string, reset: boolean, age_ms: number, package: string, total_frames: number, janky_frames: number, \
            janky_pct: number|null, p50_ms: number|null, p90_ms: number|null, p95_ms: number|null, p99_ms: number|null, missed_vsync: number, \
            high_input_latency: number, slow_ui_thread: number, slow_bitmap_uploads: number, slow_draw_commands: number, \
            deadline_missed: number, fps_moving: number|null, moving_s: number, idle_gaps: number, refresh_hz: number|null}",
    ),
    (
        "stream_start",
        "{stream_id: string, whip_resource: string, whep_url?: string, lease_ttl_s: number, device: string, shared: boolean, reason?: string,
            fps: number, max_size: number|null, bitrate: number, bitrate_note?: string, screen_note?: string, input?: boolean, input_note?: string}",
    ),
    ("stream_status", "{...@stream}"),
    ("stream_stop", "{...@stream, deleted: boolean, delete_error?: string}"),
    ("streams", "[{...@stream}]"),
    (
        "record_start",
        "{id: string, lease_token: string, state: string, shared_encoder: boolean, device: string, lease_s: number|null, max_duration_s: number|null, fps: number, max_size: number|null, bitrate?: number, bitrate_note?: string, dir: string, reason?: string, screen_note?: string}",
    ),
    ("record_stop", "object"),
    ("record_status", "{...@take} | {ring: string|object, takes: [{...@take}]}"),
    ("record_mark", "{t_ns: number|null, marked?: [{id: string, t_ns: number}], ring_t_ns?: number}"),
    (
        "record_ring",
        "{armed: boolean, device: string, seconds?: number, bytes?: number, logs?: boolean, fill?: number, held_ns?: number, segments?: number, evicted?: number, saves?: number, markers?: number, owner?: number, video?: object, note?: string, error?: string}",
    ),
    (
        "record_save",
        "{id: string, device: string, dir: string, origin: object, keep: boolean, span: {t0_ns: number, t1_ns: number}, segments: number, bytes: number, tfdt_base_ns: number, markers: number}",
    ),
    ("recordings", "{recordings: [@recording_summary], next_cursor: string|null}"),
    ("recording", "object"),
    (
        "recording_events",
        "{id: string, track: \"events\"|\"logs\"|\"network\"|\"perf\"|\"signposts\", source?: string, rows: [object], next_cursor: string|null, redacted: boolean, warnings?: [string]}",
    ),
    (
        "recording_frame",
        "{width: number, height: number, png?: string, jpeg?: string, path?: string, format?: string, image_width?: number, image_height?: number, t_ns: number, requested_t_ns: number, source: \"segments\"|\"webm\"}",
    ),
    (
        "recording_attach",
        "{id: string, attached: {name: string, path: string, kind: string, t0_ns: number, t1_ns: number, record_id?: string, source?: string}, attachments: [object]}",
    ),
    (
        "recording_export",
        "{id: string, format: \"har\"|\"perfetto\"|\"automobile_plan\"|\"webm\"|\"mp4\"|\"bundle\", path: string, bytes: number, redacted: boolean, warnings: [string], start_ns?: number, duration_ns?: number, copied?: boolean, audio?: boolean, entries?: number, clipped?: number, skipped?: number, rows?: {events: number, logs: number, flows: number, samples: number, signposts: number}}",
    ),
    ("recording_delete", "{deleted: string}"),
    (
        "contrast_check",
        r#"{failing: number, scale: number, scale_source: "param"|"device"|"assumed", width?: number, height?: number, png?: string,
            path?: string, checked?: number, findings?: [@finding], appearances?: {*: object}, restored?: "light"|"dark"}"#,
    ),
    (
        "a11y_tree",
        "{source: \"ax\"|\"uiautomator\", read_ms: number, nodes: number, total: number, truncated: number, scale?: number, tree?: object, elements?: [object]}",
    ),
    (
        "a11y_element",
        "{source: \"ax\"|\"uiautomator\", read_ms: number, x: number, y: number, element: object|null, ancestors: [object], center?: {x: number, y: number}}",
    ),
    (
        "a11y_audit",
        r#"{source: string, passed: boolean, level: "aa"|"aaa", region?: {x: number, y: number, width: number, height: number}, fail_on: "error"|"warning"|"never", findings: [object], summary: {*: number}, truncated?: {total: number, omitted: number, omitted_by_rule: {*: number}}, not_evaluated: [{rule: string, reason: string}], scale?: number, baseline?: {name: string, mode: "record"|"compare"}, baseline_diff?: {new: [object], fixed: [object], unchanged: number}, backend_used?: string, fallback_reason?: string}"#,
    ),
    ("tap", r#"null|{backend_used?: string, fallback_reason?: string, target?: object, checked?: boolean, skipped?: "already-checked", after_launch?: object}"#),
    ("swipe", r#"null|{backend_used?: string, fallback_reason?: string, target?: object, found?: boolean, swipes?: number, moved_swipes?: number, reached_end?: boolean, elapsed_ms?: number, element?: object}"#),
    ("scroll", "{strokes?: number, via?: string, target?: object, found?: boolean, swipes?: number, moved_swipes?: number, reached_end?: boolean, elapsed_ms?: number, element?: object}"),
    ("pinch", "{distance_start: number, distance_end: number, scale: number, rotation_degrees: number, system_alerts?: object}"),
    ("multi_touch", "{fingers: number, finger_spacing: number, warning?: string, system_alerts?: object}"),
    ("drag_path", "null|{system_alerts?: object}"),
    ("drag_and_drop", "{hold_ms: number, duration_ms: number, release_hold_ms: number, distance: number, target?: object, system_alerts?: object}"),
    ("touch", "null"),
    ("button", r#"null|{backend_used: string, fallback_reason?: string}"#),
    (
        "type",
        r#"null|{hardware_keyboard?: string, clipboard_restored?: boolean, settle_ms?: number, note?: string, not_restored?: [string], reason?: string,
            warning?: string, mode?: "ime"|"ime_keys", keyboard_profile?: string, inserted?: string, backend_used?: string, fallback_reason?: string}"#,
    ),
    // Android's android_keycode (#2437): the keys pressed in order and the path that ran.
    (
        "key",
        r#"null|{keys: [string], keycodes: [number], long_press: boolean, hold_ms?: number, backend_used: "native"|"stock",
            fallback_reason?: string}"#,
    ),
    (
        "repair_input",
        r#"{before: {dtuhidd_active: boolean|null, path: "legacy"|"dtuhidd"|"unknown"},
            after: {dtuhidd_active: boolean|null, path: "legacy"|"dtuhidd"|"unknown"}, elapsed_ms: number}"#,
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
            not_checked: [{check: "abis"|"page_size"|"splits"|"api_level"|"signature", file?: string, reason: string}],
            files: [string], package: string|null, version_code: number|null,
            device: null|{api: number|null, abis: [string], page_size: number|null, installed: boolean|null}}"#,
    ),
    ("uninstall", "null | {already?: boolean, data_kept?: boolean, unparked?: boolean, warning?: string, backend_used?: string, fallback_reason?: string}"),
    ("launch", "{pid: number|null, activity?: string, backend_used?: string, fallback_reason?: string}"),
    ("terminate", "null | {already?: boolean, unparked?: boolean, warning?: string, backend_used?: string, fallback_reason?: string}"),
    (
        "app_state",
        r#"{bundle_id: string, state: "foreground"|"background"|"suspended"|"terminated", running: boolean, pid: number|null,
            suspended: boolean|null, backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "wait_for_app_state",
        r#"{bundle_id: string, state: "foreground"|"background"|"suspended"|"terminated", running: boolean, pid: number|null,
            suspended: boolean|null, matched: boolean, waited_ms: number, backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "background_app",
        r#"{bundle_id: string, state: "foreground"|"background"|"suspended"|"terminated", running: boolean, pid: number|null,
            suspended: boolean|null, was: string, pressed_home: boolean, killed: boolean, waited_ms: number, note?: string,
            backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "crash_app",
        r#"{bundle_id: string, pid: number, signal: string, crashed: boolean, state: string, report: string|null, waited_ms: number,
            note?: string, backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "startup_time",
        "{kind: string, method: string, runs: number, median_ms: number, p90_ms: number, min_ms: number, max_ms: number, samples_ms: [number], discarded?: [string], activity?: string, compiled?: string, \
         fully_drawn?: {median_ms: number|null, p90_ms: number|null, samples_ms: [number|null], missing: number}, os_transition_median_ms?: number}",
    ),
    (
        "wear",
        r#"{ambient: {requested: "on"|"off"|null, wakefulness: string|null, reached: boolean|null},
            surface?: {command?: string, result?: number, index?: number, shown?: boolean, applied?: boolean|null, providers?: [string],
                active?: {package: string, favorite_id: number|null, fallback: boolean},
                favorites?: [{favorite_id: number, package: string, slots: [{slot: number, type: number, provider: string|null}]}]}, backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    ("apps", "[string]|{apps: [object], installed: number, backend_used: string}"),
    (
        "users",
        r#"{count: number, current: number|null, users: [{id: number, name: string, kind: "full"|"guest"|"profile"|"restricted"|"demo"|"system",
            flags: number, flag_names: [string], running: boolean, current: boolean}], backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "setprop",
        r#"{key: string, value: string, prior: string|null, commands: [string], backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "getprop",
        r#"{count: number, properties: {*: string|null}, missing?: [string], backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "tasks",
        r#"{count: number, resumed_task: number|null, backend_used: "native"|"stock", fallback_reason?: string,
            tasks: [{id: number, user: number|null, package: string|null, affinity: string|null, root_activity: string|null,
            top_activity: string|null, mode: string|null, bounds: {left: number, top: number, right: number, bottom: number}|null,
            resumed: boolean, activities: [{component: string, index: number}]}]}"#,
    ),
    (
        "window_mode",
        r#"{task: number, package: string|null, mode: "fullscreen"|"freeform"|"pip"|"split", previous_mode: string|null,
            windowing_mode: string|null, bounds: {left: number, top: number, right: number, bottom: number}|null, changed: boolean,
            attempts: [{command: string, outcome: "ok"|"failed"|"not_reached", detail?: string}], method?: string,
            settings_before?: {*: string|null}, restore?: [{action: "put"|"delete", namespace: "global", key: string, value?: string}], backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "app_info",
        r#"{platform: "android"|"ios", bundle_id: string, version: string|null, build: string|null, debuggable: boolean, hidden?: boolean|null, suspended?: boolean|null,
            install_time: string|null, deep_links: [string], backend_used: "native"|"stock", fallback_reason?: string,
            min_sdk?: number|null, target_sdk?: number|null, update_time?: string|null, apk?: string|null,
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
        "{on: boolean, stay_on_while_plugged_in?: number, screen_timeout_ms?: number|null, commands?: [string], \
         prior?: object|null, restored?: [string], changed?: boolean, note?: string, backend_used?: \"native\"|\"stock\", \
         fallback_reason?: string}",
    ),
    ("location", "null"),
    (
        "location_route",
        r#"{device: string, platform: "android"|"ios", state: "playing"|"paused"|"finished"|"stopped"|"failed"|"idle", loop?: boolean,
            elapsed_s?: number, duration_s?: number, progress?: number, lap?: number, points?: number, leg?: number,
            distance_m?: number, total_distance_m?: number, updates?: number, interval_ms?: number,
            fix?: {latitude: number, longitude: number, altitude: number|null, speed_mps: number, bearing_deg: number}, error?: string}"#,
    ),
    (
        "privacy",
        "{bundle_id: string, service: string, action: \"grant\"|\"revoke\"|\"deny\"|\"reset\"|\"read\", granted: boolean, \
         states: {*: {state: \"granted\"|\"denied\"|\"limited\"|\"provisional\"|\"ephemeral\"|\"not_determined\"|null, service?: string, auth_value?: number|null, \
         authorization?: number|null, granted?: boolean|null, flags?: [string], settings?: {alert: boolean|null, badge: boolean|null, \
         sound: boolean|null, lock_screen: boolean|null, notification_center: boolean|null, style: \"none\"|\"banner\"|\"alert\"}|null, \
         error?: string}}, target_sdk?: number|null, \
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
        "{dpi: number|null, physical_dpi: number|null, override_dpi: number|null, resolution: string|null, \
         physical_resolution: string|null, override_resolution: string|null, commands: [string]}",
    ),
    (
        "settings",
        r#"{namespace: "system"|"secure"|"global", user?: number|"current", key?: string, value?: string|null, deleted?: boolean|null,
            count?: number, settings?: {*: string|null}}"#,
    ),
    (
        "connectivity",
        r#"{wifi: boolean|null, data: boolean|null, bluetooth: boolean|null, nfc: boolean|null, airplane: boolean|null,
            location: boolean|null, commands: [string], backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "media_session",
        r#"{sessions: [{package: string, tag: string, user_id: number, active: boolean, state: string, position_ms?: number,
            speed?: number, actions?: [string], metadata?: object, is_media_button_session: boolean}],
            media_button_session: object|null, matched?: boolean, waited_ms?: number, key?: string, handled_by?: object|null,
            previous_state?: string, state?: string, state_changed?: boolean, restore?: string,
            backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "jobs",
        r#"{package: string|null, backend_used: "native"|"stock", fallback_reason?: string, count?: number,
            jobs?: [{job_id: number, namespace?: string, user_id: number, package: string, service: string, work_manager: boolean, worker_class?: string,
            periodic: boolean, interval_ms?: number, flex_ms?: number, required_constraints: [string],
            unsatisfied_constraints: [string], network_type?: string, earliest_run_in_ms?: number,
            latest_run_in_ms?: number, pending: boolean, running: boolean}],
            workers?: [{work_id: string, worker: string, job_id?: number, state: string, unique_name?: string, tags: [string]}],
            ran?: boolean, job_id?: number, namespace?: string, forced?: boolean, output?: string,
            worker?: {work_id: string, worker: string, job_id?: number, state: string, unique_name?: string, tags: [string]}}"#,
    ),
    (
        "alarms",
        r#"{package: string|null, count: number, alarms: [{package: string, alarm_type: string, wakeup: boolean, tag?: string,
            trigger_in_ms?: number, window_ms?: number, repeat_interval_ms?: number, flags?: number, operation?: string}],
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
            attestation?: {attestation_version: number, attestation_security_level: string, keymaster_version: number,
            keymaster_security_level: string, challenge: string,
            app: {packages: [{name: string, version: number}], signature_digests: [string]}|null,
            root_of_trust: {verified_boot_key: string, device_locked: boolean, verified_boot_state: string,
            verified_boot_hash: string|null}|null, chain: [{subject: string, issuer: string}]},
            backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "haptics",
        r#"{recording: boolean, since?: string, count?: number, collapsed?: number, unparsed?: number, unparsed_lines?: [string], events: [{at_ms: number, time: string,
            kind: "oneshot"|"waveform"|"predefined"|"composed"|"other", source: "vibrator_service", duration_ms: number|null,
            amplitude: number|null, effect?: string, pattern?: [{duration_ms: number, amplitude: number|null}], repeat?: number,
            played_ms?: number, status?: string, usage?: string, package?: string, uid?: number, reason?: string, collapsed_before?: number}],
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
        r#"{id?: string, revision?: number, uploaded?: [string], saved?: object|[object]|null, pin?: object|null, pin_error?: string, deleted?: boolean, cleared?: number,
            advanced_ms?: number, fired?: number|null, delivered?: string, queued?: string, simulated?: boolean, items?: [object], media_sent?: string, item?: string, path?: string, bytes?: number, sha256?: string,
            into?: string, removed?: [string], device?: object, device_revision?: number|null, dismissed?: [string],
            event?: {sequence: number, kind: string, name: string|null, payload: any}|null, timed_out?: boolean, waited_ms?: number,
            preview?: {running: boolean, url?: string, page_url?: string, port?: number}, connected?: boolean, supported_commands?: [string]|null,
            via?: "host_art"|"ctrlproxy"|"prototype_agent", restarted?: boolean, ended?: [string], stood_in?: [object],
            screen?: {drawn: boolean, first_frame_ms: number|null, last_frame_ms: number|null, settled: boolean, texts: [string]}|null,
            prototypes?: [{id: string, shown: boolean, revision: number|null, revisions: [{revision: number, operation: "show"|"patch",
            device_revision: number|null, time_ms: number, bytes: number}], events: {pending: number, last_sequence: number|null, dropped: number}|null}]|object,
            backend_used: "native"}"#,
    ),
    (
        "push_file",
        r#"{host_path: string, device_path: string, bytes: number, backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "pull_file",
        r#"{device_path?: string, host_path?: string, bytes?: number, bundle_id?: string,
            apks?: [{device_path: string, host_path: string, bytes: number}], backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "system",
        r#"{dnd: "off"|"priority"|"alarms"|"none"|null, animation_scale: number|null, animation_scales: {window: number|null,
            transition: number|null, animator: number|null}, brightness: number|null, brightness_auto: boolean|null,
            screen_timeout_ms: number|null, commands: [string]}"#,
    ),
    (
        "content",
        r#"{action: "query"|"insert"|"update"|"delete"|"call", uri: string, command: string, backend_used: "native"|"stock", fallback_reason?: string,
            columns?: [string], count?: number, rows?: [{*: string|null}], output?: string,
            result?: string|null, bundle?: {*: string|null}|null}"#,
    ),
    (
        "seed",
        r#"{namespace: string, backend_used: "native"|"stock", fallback_reason?: string, notes?: [string],
            removed: {contacts?: number, calendar?: number, call_log?: number, sms_inbox?: number},
            inserted: {contacts?: number, calendar?: number, call_log?: number, sms_inbox?: number}}"#,
    ),
    (
        "widgets",
        r#"{count?: number, providers?: [{provider: string, package: string, user: number, min: {width: number, height: number, unit: string},
            min_resize: {width: number, height: number, unit: string}, update_period_ms: number, resize_mode: number,
            categories: [string], zombie: boolean}], widgets?: [{id?: number, provider?: string|null, user?: number,
            host?: {package: string, id: number}, simee_bound?: boolean, name?: string|null, bounds?: object, texts?: [string],
            class?: string}], skipped?: number, id?: number, provider?: string, host?: {package: string, id: number}, on_home_screen?: boolean,
            removed?: boolean, backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "ime",
        r#"{action: "list"|"enable"|"disable"|"set"|"current"|"reset", current: string|null, enabled: [string],
            installed?: [string], previous?: string|null, commands: [string], backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "clock",
        r#"{auto_time: boolean|null, epoch_s: number, time_zone: string|null, utc_offset: string|null, utc_offset_s: number|null, host_epoch_s: number,
            skew_s: number, commands: [string]}"#,
    ),
    ("clipboard_get", "{text: string, url?: string, types?: [string]}"),
    ("clipboard_set", "null"),
    (
        "locale",
        "{setting: string, value: [string]|string|boolean|null, bundle_id?: string, commands: [string], restarted: boolean, \
         restart_ms?: number, note: string}",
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
    ("ca_debug_state", "[{id: number, option: string, label: string, on: any}]"),
    ("reset_keychain", "null"),
    (
        "keychain_items",
        r#"{bundle_id: string, groups: [string], items?: [{class: string, group: string|null, account?: string, service?: string,
            server?: string, label?: string, tag?: string, port?: number, accessible: string|null, synchronizable: boolean,
            created: string|null, modified: string|null}], deleted?: [object], note?: string,
            backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    ("memory_warning", "null | {scope: \"device\", backend_used: \"native\", note?: string}"),
    ("notify", "null | {name: string, state: number|null, backend_used: \"native\"}"),
    // Android's enroll (#2473) answers what it did; every action says what it was (#4207).
    (
        "biometric",
        "{enrolled: boolean, finger_id: number, enrolled_before: number, enrolled_count: number, touches: number, \
         taps: [string], pin_entries: number} | {action: string, face?: boolean, finger_id?: number, note?: string, enrolled?: boolean, enrolled_count?: number, enrolled_before?: number, already?: boolean}",
    ),
    // Android intents and app links over adb (#2440).
    (
        "intent",
        r#"{kind: "start"|"broadcast"|"service", command: string, intent?: string, result?: number, status?: string,
            activity?: string, launch_state?: string, total_time_ms?: number, warning?: string, dry_run?: boolean,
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
    ("exec", "{pid: number|null, stdout: string, stderr: string, exit_code?: number|null, truncated?: boolean}"),
    (
        "logs",
        "[string] | {stream_stopped: boolean, lines: [string]} | {lines: [string], buffers?: [string], cleared?: boolean, backend_used: string, fallback_reason?: string, warning?: string}",
    ),
    (
        "processes",
        "[{pid: number, ppid: number, cpu: number, rss_kb: number, elapsed: string, name: string, path: string, package?: string|null}]",
    ),
    ("kill", "null"),
    (
        "connections",
        "[{pid: number|null, process: string, protocol: string, local: string, remote: string, state: string, uid?: number, bytes_in?: number, bytes_out?: number, opened?: number, host?: string} | {kind: string, id: number, name: string, type: string, rcode: string|null, addresses: [string], cnames: [string], asked: number|null, answered: number|null}]",
    ),
    ("traffic", "[{pid: number|null, process: string, bytes_in: number, bytes_out: number, uid?: number}]"),
    (
        "mem_leaks",
        "{...@mem, leak_count: number, stacks: boolean, leaks: [object], nodes?: number|null, malloced_bytes?: number|null,
            leaked_bytes?: number|null, note?: string, listed_count?: number, truncated?: boolean, abi?: string}",
    ),
    (
        "mem_heap",
        "{...@mem, classes: [object], zones?: number|null, nodes?: number|null, bytes?: number|null, class_count?: number,
            heaps?: [{heap: string, nodes: number, bytes: number}], record?: @record, note?: string, retained?: object,
            retained_error?: string}",
    ),
    (
        "mem_vmmap",
        "{...@mem, regions: [object], total: object|null, readonly_libraries?: object, writable_regions?: object,
            malloc_zones?: [object], malloc_total?: object|null, rollup?: object}",
    ),
    (
        "mem_meminfo",
        "{...@mem, total_pss_bytes: number, total: object, categories: [object], dalvik_details?: [object], objects: {*: number}}",
    ),
    (
        "mem_alloc_sites",
        "{...@mem, total_bytes: number, live_bytes: number, record_count: number, site_count: number, truncated: boolean,
            sites: [{count: number, bytes: number, zygote_count: number, sizes: [{size: number, count: number}],
            stack: [{address: string, image?: string, offset?: string}]}], note: string}",
    ),
    (
        "ui_updates",
        "{platform: string, framework: string, source: string, app: string, duration_ms: number, exact: boolean, frames: number|null,
            passes: number|null, updates: number, skips: number|null, update_ms: number|null,
            nodes: [{name: string, file: string|null, line: number|null, updates: number, skips: number|null, total_ms: number|null,
            causes: [string], cause?: {*: number}|null}], truncated: number, per_frame: [{t_ms: number, updates: number, update_ms: number}]|null,
            record: string|null, limits: [string]}",
    ),
    (
        "method_trace",
        "{platform: string, framework: string, source: string, app: string, pid: number, duration_ms: number, exact: boolean,
            trace_bytes: number, records: number, calls: number, composable_calls: number,
            composables: [@trace_node], composables_truncated: number, methods: [@trace_node], methods_truncated: number,
            threads: [{id: number, name: string, calls: number}], limits: [string]}",
    ),
    (
        "profile_vm",
        "{platform: string, requested_hz: number, rate_hz: number, duration_ms: number, vcpus: number, rounds: number,
            missed_rounds: number, slowed: number, unreadable: number, dropped: number, samples: number,
            overhead: {fraction: number, per_sample_ns: number},
            shares: {kernel: number, user: number, idle: number, kernel_of_busy: number}, kernel_symbols: boolean,
            top: [{function: string, kind: \"kernel\"|\"native\"|\"jit\"|\"unknown\", samples: number, share_of_busy: number}],
            raw: string, folded: string, trace: string, limits: [string]}",
    ),
    (
        "touch_latency",
        r#"{gesture: "tap"|"swipe", n: number, missed: number, median_ms: number|null, p90_ms: number|null,
            p99_ms: number|null, max_ms: number|null, x: number, y: number}"#,
    ),
    (
        "mem_history",
        "{...@mem, events: [{event: string, start: string, end: string, size: number|null, stack: [@frame]}], address: string}",
    ),
    (
        "hang_watch",
        "{watching: boolean, pid: number, bundle_id: string|null, threshold_ms?: number, events?: [{seq: number, kind: string, source?: string, stall_kind?: string, pid: number, bundle_id: string|null, threshold_ms: number, stalled_ms?: number, at_ms: number, stack: string|null, error: string|null}]}",
    ),
    ("containers", "[{bundle_id: string, data: string|null, bundle: string|null, data_bytes: number|null, bundle_bytes: number|null}]"),
    ("ls", "[{name: string, dir: boolean, bytes: number}]"),
    ("read", "{bytes: number, base64: string, text: string|null}"),
    ("write", "null"),
    ("rm", "null"),
    ("du", "{bytes: number}"),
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
            reset?: boolean, missed?: number}",
    ),
    (
        "sdk_events",
        r#"{events: [{bundle_id: string, kind: string, seq: number, event: object}], cursor: string|null, dropped: number,
            connected: boolean, backend_used: "native"}"#,
    ),
    (
        "observe",
        r#"{wire: number, frame: string, platform: string, device: string, epoch: string, seq: number, captured_ns: number,
            device_uptime_ms: number, source: string, read_ms: number, automation?: boolean, displays: [object], focus: object|null,
            errors?: [{pid: number, app: string|null, error: string}], keyboard?: object,
            a11y_focus?: {window: number, node: string}|null, primary_window?: {window: number, app: string|null}|null,
            window_state?: {package: string|null, class: string|null}, foreground_activity?: string|null,
            screen_identity?: {platform: "android"|"ios", source: "heuristic"|"sdk", confidence: "high"|"medium"|"low", key: string,
                               components: {bundle_id?: string, navigation_route?: string, navigation_title?: string, selected_tab?: string, modal_class?: string, modal_title?: string,
                               presentation?: string, focused_element_id?: string, keyboard_visible?: boolean}}|null,
            hidden_regions?: [{window: number, bounds: object, reason: string, area_percent: number}],
            suggestions?: [{type: "input"|"toggle"|"scroll"|"navigation"|"action", label: string|null, confidence: number, method: "tap"|"swipe",
                            params: object, window: number, key: string}],
            scope?: {applied: [string], nodes_before: number, nodes_after: number, app?: string, region?: object},
            view?: {name: "automobile"|"raw", display: number, api: number|null}, incomplete?: string, truncation?: [string], sources?: [string],
            covered?: [{window: number, node: string, label: string, bounds: object, by: {window: number, node: string, label: string},
            nodes: [object], nodes_omitted?: number}], covered_omitted?: number, other_displays?: [object],
            screenshot?: {png?: string, width: number, height: number, captured_ns: number, seq: number, skew_ms: number|null, backend_used?: string, fallback_reason?: string},
            supplement?: {merged: boolean, source?: string, reason?: string, window?: number, nodes?: number, package?: string, why?: string},
            windows: [{id: number, kind: string, app: string|null, bounds: object, display: number, layer: number, active: boolean,
            focused: boolean, incomplete?: string, hash: string, root: object|null}], backend_used: "native"|"stock"}"#,
    ),
    ("watch", "{cursor: string|null, frames: [object], reset?: boolean, ended?: boolean, error?: string, screenshot?: {png?: string, width: number, height: number, captured_ns: number, seq: number, skew_ms: number|null, backend_used?: string, fallback_reason?: string}}"),
    ("observe_stop", "{stopped: boolean, watch_ended: boolean}"),
    ("act", "{accepted: boolean, offered: boolean|null, window: number, key: string, action: string, value?: string|null, secure?: boolean, verified?: boolean, warning?: string, via?: string, ax_error?: number, at?: {x: number, y: number}, no_tap?: string, custom_actions?: [string], link?: string|null, backend_used?: string, settle?: object, system_alerts?: object}"),
    ("global_action", "{accepted: boolean, action: string, via?: string}"),
    (
        "keyboard",
        r#"{shown: boolean, type: string|null, return_key: string|null, return_label: string|null, window: number|null,
            hidden?: boolean, warning?: string, backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "focus_navigate",
        r#"{success: boolean, status: "focused"|"max_steps"|"stuck", steps: number, selected: boolean,
            path: [{text?: string, content_desc?: string, resource_id?: string, descendant_label?: string, bounds: object, window: number, node: string}],
            focused_element: object|null, message?: string, blocked_by?: "ime"|"editable", escapes?: ["back"|"tab"],
            backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "screen_reader_nav",
        r#"{reader: "talkback"|"voiceover", action: string, via: "gesture"|"action", gesture: string|null, count: number, sent: number,
            moves: number, moved: boolean|null, changed?: boolean, focused: object|null, visited?: [object], note?: string,
            focus_error?: string}"#,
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
            buttons: [{window: number, key: string, label: string|null, kind: "allow"|"allow_once"|"deny"|"other", id?: string,
            bounds: object|null}], window: number|null, process?: string, system_process: boolean},
            pressed?: {window: number, key: string, label: string|null, kind: string, id?: string, bounds: object|null}, via?: string,
            backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "wait_for",
        r#"{for: "appear"|"disappear"|"clickable"|"focused"|"text_equals"|"count_stable"|"stable", matched: boolean, waited_ms: number,
            polls: number, target?: object, count?: number, reason?: string, on_screen?: [string],
            backend_used?: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "nav_graph",
        r#"{app: string, current: string|null, start: string|null, recording: boolean,
            screens: [{id: string, source: string, activity: string|null, visits: number, first_seen_ms: number, last_seen_ms: number}],
            transitions: [{id: number, from: string, to: string, method: string, params: object, replayable: boolean, count: number,
            failures: number, last_seen_ms: number}]}"#,
    ),
    (
        "navigate_to",
        r#"{reached: boolean, screen: string, current: string|null, path: [string], steps: number, duration_ms: number, error?: string}"#,
    ),
    (
        "explore",
        r#"{app: string, stopped?: string, interactions?: number, screens?: [string], new_screens?: [string], new_transitions?: number,
            coverage?: {pressed: number, found: number, percent: number}, current?: string|null, duration_ms?: number,
            holds?: number, transitions?: [{id: number, from: string, to: string, holds: boolean, ended: string|null, error?: string}],
            dry_run?: boolean, found?: number,
            plan?: [{method: string, params: object, label: string|null, score: number, leads_to: string|null}]}"#,
    ),
    (
        "share_sheet",
        r#"{kind?: "android_intentresolver"|"android_legacy"|"ios_activity_view_controller", collapsed?: boolean,
            targets?: [{label: string, title: string, kind: "app"|"direct"|"action", app_id?: string, position?: object, suggested?: boolean, bounds: object}],
            selected?: object, closed?: boolean, choices?: [string], backend_used?: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "set_ui_state",
        r#"{set: boolean, fields: [{selector: object, kind: "text"|"switch"|"wheel"|"menu"|null, ok: boolean, changed: boolean,
            verified: boolean|null, observed?: string, normalized?: boolean, error?: string, not_attempted?: boolean}],
            changed: number, waited_ms: number, backend_used?: "native"|"stock", fallback_reason?: string}"#,
    ),
    ("hit_test", "{hit: boolean, window: number|null, key: string|null, node: object|null, seq: number}"),
    (
        "foreground",
        r#"{bundle_id: string|null, pid: number|null, activity: string|null, task_id: number|null, user: number|null,
            screen_on: boolean|null, locked: boolean|null, keyguard_showing: boolean|null, secure: boolean|null,
            rotation: number|null, orientation: string|null, app_switcher: boolean|null, backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "wake_and_unlock",
        r#"{unlocked: boolean, was_asleep: boolean, was_locked: boolean, steps: ["wake"|"dismiss"|"enter_pin"], state: object,
            backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    ("db_list", "[{path: string, name: string, container: string, bytes: number, wal_bytes: number|null, readable: boolean|null, empty: boolean|null}]"),
    (
        "db_tables",
        "[{name: string|null, type: string|null, sql: string|null, columns: [{name: any, type: any, not_null: boolean, default: any, pk: number, \
         attribute?: string, attribute_type?: string|null, relationship?: string}], entities?: [string]}]",
    ),
    (
        "db_query",
        "{columns: [string], rows: [[any]], row_count: number, truncated: boolean, token: string|null, other_sets?: number, note?: string} \
         | {unchanged: boolean, token: string}",
    ),
    (
        "db_exec",
        r#"{changes: number|null, columns: [string], rows: [[any]], truncated: boolean, app: "untouched"|"stopped", running: boolean|null,
            through: "sqlite_locking", note: string}"#,
    ),
    (
        "crash_reports",
        "[string] | [{at: string|null, kind: \"crash\"|\"watchdog\"|\"anr\"|\"native_crash\"|\"incomplete\", tag: string|null, process: string|null, pid: number|null, package: string|null,
            summary: string|null, path?: string, report?: string}] | {reports: [string], details?: [object], pending: boolean|null, pending_unknown?: string,
            unreported: [{pid: number, process: string, reason: string}]}",
    ),
    (
        "stand_ins",
        r#"{stand_ins: [{app: string, feature: string, instead: string, evidence: string, at: string}],
            backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    ("logs_watch", "{cursor: string, lines: [string], more?: boolean, missed?: boolean, rebooted?: boolean}"),
    (
        "failures_watch",
        "{cursor: string, failures: [{at: string, kind: \"crash\"|\"anr\"|\"native_crash\"|\"watchdog\", tag: string, process: string|null, pid: number|null,
            package: string|null, summary: string|null, report: string, path?: string}], missed_possible?: boolean, rebooted?: boolean, incomplete?: string}",
    ),
    (
        "info",
        "{device: @device, data_path?: string, runtime_root?: string|null, avd_dir?: string|null, system_image?: string|null,
            profile?: @profile|null, running?: object|null, input?: object|null,
            disk_full?: [{disk: string, writes: number, seconds: number, image: string}]}",
    ),
    (
        "network_shape",
        r#"{profile: @shape, proxy_port: number|null, injected: boolean, inject_mode: "none"|"launchd"|"boot", boot_injected?: boolean,
            reboot_required?: boolean, profile_path?: string,
            commands?: [string], fail?: @net_fail, dns_flushed?: boolean, warnings?: [string]}"#,
    ),
    (
        "network_state",
        "{profile: @shape, fail?: @net_fail, proxy_port: number|null, injected: boolean, boot_injected: boolean, network_status?: [string],
            inspecting?: boolean, pinned?: [string], trust_note?: string, inspected_by?: number, stale?: {pid?: number, since_ms?: number,
            ca_sha256?: [string], proxy_port?: number|null, guest_proxy?: string|null, trusted?: boolean, note: string}}",
    ),
    (
        "network_flows",
        r#"[@flow] | {flows: [@flow], first_seq: number, next_seq: number, dropped: number, seq_status?: "dropped"|"not_yet", note?: string}"#,
    ),
    (
        "network_stats",
        "{requests: number, errors: number, error_rate: number, avg_ms: number|null, p50_ms: number|null, p95_ms: number|null,
            bytes_up: number, bytes_down: number, next_seq: number, dropped: number, hosts: [{scheme: string|null, host: string, port: number,
            requests: number, errors: number, error_rate: number, avg_ms: number|null, p50_ms: number|null, p95_ms: number|null,
            bytes_up: number, bytes_down: number, endpoints: [{method: string, path: string|null, requests: number, errors: number,
            error_rate: number, avg_ms: number|null, p50_ms: number|null, p95_ms: number|null, bytes_up: number, bytes_down: number}]}]}",
    ),
    (
        "network_har",
        "{path: string, bytes: number, entries: number, tunnels_skipped: number, flows_dropped: number, bodies_dropped: number,
            headers_dropped: number, bodies_truncated: number, bodies: boolean, reveal: boolean, note?: string}",
    ),
    ("network_mock", "{rules: number, file: string|null, inspecting: boolean, note?: string}"),
    ("network_mocks", "{rules: [object], hits: [{id: string, hits: number, ended: boolean}], file: string|null, error: string|null, inspecting: boolean}"),
    ("network_breakpoints", "{rules: number, inspecting: boolean, note?: string}"),
    (
        "network_paused",
        r#"{paused: [{id: string, breakpoint: string, stage: "request"|"response", method: string, host: string, path: string,
            request_headers: [[string]], started_ms: number, held_ms: number, timeout_ms: number, remaining_ms: number,
            status?: number, response_headers?: [[string]]}], breakpoints: [object], inspecting: boolean}"#,
    ),
    ("network_release", r#"{released: string, breakpoint: string, stage: "request"|"response", edited: boolean, held_ms: number}"#),
    (
        "network_replay",
        "{flow: number, new_flow: number|null, method: string, url: string, protocol: string, status: number|null, status_text: string|null, outcome: string,
            error: string|null, millis: number, ttfb_ms: number|null, request_body_size: number, response_headers: [[string]],
            response_body_size: number|null, content_type: string|null, response_body: @body|null, trailers_dropped: number}",
    ),
    (
        "network_inspect",
        r#"{inspecting: boolean, proxy_port?: number, guest_proxy?: string, ca?: {label: string, subject: string, sha256: string, not_after: number,
            certificate: string}, trust?: string, trust_note?: string, body_limit?: number, was_inspecting?: boolean,
            ca_removed?: boolean, proxy_cleared?: boolean, recovered?: boolean, note?: string}"#,
    ),
    ("network_clear", "null|{injected: boolean, boot_injected: boolean, reboot_required: boolean}"),
    (
        "port_reverse",
        r#"{running: boolean, reverses: [{device_port: number, host_port: number, recorded: boolean, active: boolean|null, reachable?: boolean|null, unreachable_reason?: string}], note?: string}"#,
    ),
    ("fault", r#"{kind: string, commands: [string], state: {...@fault_state_fields}, bucket?: string, inactive?: boolean|null, note?: string, ballast_bytes?: number, memory_mb?: number, already?: boolean, profile?: string, on?: boolean, steps?: [string], results?: [object]}"#),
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
        r#"{count: number, notifications: [{key: string, bundle_id: string, id: number, tag: string|null, channel: string|null, importance: number|null, title: string|null, text: string|null, sub_text: string|null, big_text: string|null, lines: [string], conversation_title: string|null, entries: [{sender: string|null, text: string|null}], ongoing: boolean, clearable: boolean, group_summary: boolean, picture: boolean, actions: [string], posted_ms: number|null, updated_ms: number|null}], backend_used: "native"|"stock", fallback_reason?: string} | {count: number, notifications: [{key: string, bundle_id: string, app: string|null, identifier: string, title: string|null, subtitle: string|null, text: string|null, thread: string|null, posted_ms: number, updated_ms: number}], source: "store", backend_used: "native"} | {count: number, notifications: [{app: string|null, title: string|null, text: string|null, time: string|null, stacked: boolean}], source: "screen", warning?: string, fallback_reason?: string, backend_used?: "native"}"#,
    ),
    (
        "notifications_watch",
        r#"{cursor: string, added: [{key: string, bundle_id: string, id: number, tag: string|null, channel: string|null, importance: number|null, title: string|null, text: string|null, sub_text: string|null, big_text: string|null, lines: [string], conversation_title: string|null, entries: [{sender: string|null, text: string|null}], ongoing: boolean, clearable: boolean, group_summary: boolean, picture: boolean, actions: [string], posted_ms: number|null, updated_ms: number|null, again: boolean}], removed: [{key: string, bundle_id: string|null}], backend_used: "native"|"stock", fallback_reason?: string} | {cursor: string, added: [{key: string, bundle_id: string, app: string|null, identifier: string, title: string|null, subtitle: string|null, text: string|null, thread: string|null, posted_ms: number, updated_ms: number, again: boolean}], removed: [{key: string, bundle_id: string|null}], source: "store", backend_used: "native"}"#,
    ),
    (
        "notification",
        r#"{action: "find"|"wait"|"tap"|"dismiss"|"reply"|"clear_all", notification?: object, cursor?: string, absent?: boolean, button?: string, cleared?: [object], kept?: number, source?: "store"|"screen", locked?: boolean, waited_ms: number, warning?: string, backend_used?: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "notification_post",
        r#"{tag: string, notification: {key: string, bundle_id: string, id: number, tag: string|null, channel: string|null, importance: number|null, title: string|null, text: string|null, sub_text: string|null, big_text: string|null, lines: [string], conversation_title: string|null, entries: [{sender: string|null, text: string|null}], ongoing: boolean, clearable: boolean, group_summary: boolean, picture: boolean, actions: [string], posted_ms: number|null, updated_ms: number|null}, backend_used: "native"|"stock", fallback_reason?: string} | {via: "push", bundle_id: string, note: string, backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "notification_policy",
        r#"{listeners: [string], dnd_access: [string], changes: [{listener?: string, allowed?: boolean, dnd_access?: boolean, notifications_enabled?: boolean, bundle_id?: string}], bundle_id?: string, notifications_enabled?: boolean|null, notifications_error?: string, importance?: string|null, channels?: [{id: string, name: string|null, importance: number|null}]|null, channels_error?: string, backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "app_compat",
        "{bundle_id: string|null, count: number, changes: [{id: number, name: string|null, enable_since_target_sdk: number|null, disabled: boolean, \
         logging_only: boolean, overridable: boolean, override: boolean|null}]} | {action: string, bundle_id: string, \
         changes: [{change: string, name: string|null, result: string, already: boolean}], app_killed: boolean}",
    ),
    (
        "inspect_ca",
        r#"{ca: {label: string, subject: string, issuer: string, sha256: string, not_before: number, not_after: number, expires: string,
            expired: boolean, certificate: string}|null, directory: string, devices: [{platform: string, device: string, inspecting: boolean,
            pid: number, since_ms: number, proxy_port: number|null, ca_sha256: [string], current: boolean}], note?: string}"#,
    ),
    (
        "certs",
        r#"{platform: "android"|"ios", system: number, user: number, certs: [{sha256: string, label: string, subject: string,
            issuer: string, not_before: number, not_after: number, expires: string, expired: boolean, is_ca: boolean,
            store: "system"|"user", removable: boolean, simee: boolean, file?: string, added?: boolean, disabled?: boolean, declared?: boolean}],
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
        r#"{frames?: number, sample_rate?: number, duration_ms?: number, rms?: number, peak?: number, dbfs?: number, path?: string|null,
            error?: string, channels?: number, dropped_frames?: number, format?: string|null, peak_hz?: number|null,
            silence_ms?: number, gaps?: [{start_ms: number, duration_ms: number}], gap_count?: number,
            degraded?: {since_ms: number, failures: number, message: string},
            permission?: {name: string, state: "granted"|"likely_missing"|"unknown", note: string|null}, warning?: string}"#,
    ),
    ("audio_mute", "{muted: boolean}"),
    (
        "mic_source",
        r#"{source: "off"|"silence"|"tone"|"file", hz: number|null, gain: number|null, path: string|null, bundle_id: string|null, note: string,
            loop: boolean|null, delay_ms: number|null, duration_ms: number|null, state?: "off"|"waiting"|"playing"|"ended", heard_ms?: number}"#,
    ),
    (
        "screenshot_compare",
        r#"{same: boolean, recorded: boolean, baseline: string, baseline_path: string, profile: @visual_profile, target: {x: number, y: number, width: number, height: number}} |
            {same: boolean, score: number, changed_pct: number, metric: "pixel"|"ssim"|"delta_e", width: number, height: number,
            compared: number, differing: number, antialiased: number, a?: string, b?: string, recorded?: boolean, baseline?: string, baseline_path?: string,
            baseline_recorded_unix?: number, profile?: @visual_profile, target?: {x: number, y: number, width: number, height: number}, diff_path?: string|null,
            text_changes?: [{kind: "changed"|"moved"|"appeared"|"disappeared", text: string, was?: string, bounds: object, from?: object}], text_changes_total?: number, masks: [{x: number, y: number, width: number, height: number}],
            regions: [{rect: {x: number, y: number, width: number, height: number}, kind: "noise"|"content", ssim: number, shift: number,
            pixels: number, node?: {id: string, role: string, label: string|null, identifier: string|null}}]}"#,
    ),
    (
        "gym_check",
        r#"{pass: boolean, score: number, passed: number, failed: number, errors: number, total: number, judged: number,
            which: "success"|"precondition", task: string|null, reader_stopped?: boolean, warning?: string, params: {*: string}, device?: string, platform?: "android"|"ios",
            results: [{index: number, kind: string, status: "pass"|"fail"|"error"|"judge", passed: boolean, detail: string, observed?: any,
            via?: "root"}]}"#,
    ),
    (
        "plan_run",
        r#"{run: string, device: string, plan: string, status: "passed"|"failed"|"canceled"|"interrupted"|"skipped", error?: string, started_ms: number,
            ended_ms: number, duration_ms: number, pid: number, steps: [{index: number, tool: string, label?: string,
            status: "passed"|"skipped"|"failed"|"interrupted", attempts: number, start_ms: number, end_ms: number, duration_ms: number,
            calls: [{method: string, args: object}], error?: string, expected_failure?: boolean,
            expectations?: [{label: string, passed: boolean, error?: string}], capture_file?: string, capture_error?: string,
            device?: string, skip_reason?: string, source?: string, ignored?: [string], section?: {lock: string, device_count: number,
            wait_ms: number, hold_ms: number, steps: [{index: number, tool: string, status: string, attempts: number, error?: string,
            skip_reason?: string, ignored?: [string]}]}}]}"#,
    ),
    (
        "plan_suite",
        r#"{suite: string, device: string, dir: string, status: "passed"|"failed", total: number, passed: number, skipped: number, failed: number,
            errors: number, canceled: number, interrupted: number, not_run: number, started_ms: number, duration_ms: number, reruns: [string],
            report: string, results: [{index: number, plan: string, path: string, name?: string, run?: string,
            status: "passed"|"skipped"|"failed"|"canceled"|"interrupted"|"error"|"not_run", duration_ms?: number, record?: string, error?: string, rerun?: string}]}"#,
    ),
    (
        "plan_list",
        r#"{dir: string, count: number, plans: [{plan: string, path: string, name?: string, steps?: number, error?: string}]}"#,
    ),
    (
        "plan_status",
        r#"{run: string, device?: string, plan?: string, status: "running"|"passed"|"failed"|"canceled"|"interrupted"|"skipped", error?: string,
            started_ms?: number, ended_ms?: number, duration_ms?: number, steps?: [object]}"#,
    ),
    (
        "plan_runs",
        r#"{total: number, days: number, runs: [{run: string, plan: string|null, device: string|null, status: string, started_ms: number, ended_ms?: number,
            duration_ms?: number, steps: number, error?: string, failed_step?: {index: number, tool: string, label?: string}}],
            plans: [{plan: string, runs: number, passed: number, failed: number, pass_rate: number|null, average_ms: number|null, deviation_ms: number|null,
            last_ms: number, last_status: string, last_started_ms: number, steps: [{index: number, tool: string, label?: string, passed: number, failed: number,
            pass_rate: number|null, average_ms: number|null, deviation_ms: number|null, last_ms: number, last_status: string, last_started_ms: number}]}],
            failures: [{plan: string, tool: string|null, label: string|null, index: number|null, error: string, count: number, first_started_ms: number,
            last_started_ms: number, last_run: string, devices: [string]}]}"#,
    ),
    (
        "record_calls",
        r#"{device: string, recording: boolean, name?: string|null, started_ms?: number, duration_ms?: number, calls?: number, steps?: number,
            warnings?: [string], touches?: boolean, already_active?: boolean, plan?: string}"#,
    ),
    ("plan_cancel", r#"{run: string, canceled: boolean, status: "running"}"#),
    (
        "prototype_export",
        r#"{id: any, format: "compose"|"swiftui"|"embed"|"web", name?: string, package?: string, warnings: [string], requires?: [string], icons_missing?: [string],
            frame?: string, images_missing?: [string], device?: string, revision?: number, revisions?: [number], device_revision?: number,
            bytes: number, sha256: string, source?: string, path?: string}"#,
    ),
    (
        "prototype_run",
        r#"{id: string, status: "done"|"step_failed", ok: boolean, steps: [{step: string, ok: boolean, clock_ms: number, event?: object, screen?: object, error?: string}],
            screen: {shown: boolean, clock_ms: number, state: object, data: any, stacks: object, pages: object,
            nodes: [{type: string, id?: string, testTag?: string, text?: string, conditional?: boolean}]}, error?: string}"#,
    ),
    (
        "prototype_stamp",
        r#"{id: string, platform: "android"|"ios", package?: string, bundle_id?: string, label: string, link_scheme: string, permissions: [string], icon: "asset"|"monogram"|"template",
            icon_background: string, splash_background?: string, assets: [string], assets_missing: [string], signer?: string,
            template: {name: string, path: string, sha256: string}, path: string, bytes?: number, sha256?: string, duration_ms: number}"#,
    ),
    (
        "demo_list",
        r#"{dir: string, benchmarks: string, invalid: number, clips: [{path: string, feature?: string, title?: string, duration_s?: number,
            needs?: ["macos"|"ios-simulator"|"android-emulator"|"synthetic"], synthetic?: boolean, steps?: number, error?: string}]}"#,
    ),
    (
        "build_app",
        r#"{status: "built"|"failed"|"timeout"|"no_artifact", built: boolean, tool: "xcode"|"gradle"|"bazel",
            target_os: "ios"|"tvos"|"watchos"|"visionos"|"android"|null, artifact?: string, artifacts?: [string], errors?: [string], exit_code?: number,
            duration_ms: number, command: [string], output: string, output_truncated: boolean}"#,
    ),
    (
        "host_app",
        r#"{status: "done"|"step_failed"|"crashed"|"not_started"|"refused"|"timeout"|"exit"|"crash", ok: boolean, platform: "android"|"ios", package?: string, activity?: string, bundle_id?: string, start_ms?: number,
            steps: [{step: string, ok: boolean, ms: number, activity?: string, home?: boolean, settled?: boolean, texts: [string], x?: number, y?: number, elements?: [object],
            screenshot?: object, error?: string, stood_in?: [{kind: "service"|"native"|"library"|"outside", name: string, from?: string, harmless?: string}]}],
            stood_in: [{kind: "service"|"native"|"library"|"outside", name: string, from?: string, harmless?: string}], exact: boolean, sandboxed: boolean, network?: boolean,
            refused?: {kind: string, name: string, from?: string}, error?: string, stack?: string, screen: {width: number, height: number, dpi?: number, scale?: number},
            runtime: {release: string, api?: number, build?: string}, pid: number, duration_ms: number, timeout_s: number, output: string, output_truncated: boolean, backend_used: "native"}"#,
    ),
    (
        "host_test",
        r#"{status: "passed"|"failed"|"timeout"|"exit"|"crash"|"no_tests", passed: boolean, summary: string, tests: number, ok: number, failures: number,
            errors: number, ignored: number, assumption_failures: number, duration_ms: number,
            ending: {kind: "completed"|"timeout"|"exit"|"crash", timeout_s?: number, exit_code?: number, signal?: number, during?: {class: string, test: string}},
            results: [{class: string, test: string, status: "ok"|"failure"|"error"|"ignored"|"assumption_failure", code: number, current: number,
            duration_ms: number, stack?: string}], notes?: [string], prepare_ms?: number, output: string, output_truncated: boolean, timeout_s: number,
            runtime?: {release: string, profile: "jvm"|"framework", api: number|null, path: string}, pids?: [number], shards?: number, jobs?: number,
            bazel?: {command: string, target: string, test_ms: number|null}, gradle?: {command: string, task: string, reports: number}, backend_used: "native"|"stock", fallback_reason?: string}"#,
    ),
    (
        "demo_render",
        r#"{clip: string, quality: "draft"|"final", duration_s: number, state: "planned"|"finished", frames: number, fps: number, width: number,
            height: number, duration_ms: number, renderer: "software", rendered?: number, path?: string, bytes?: number, warnings: [string]}"#,
    ),
    (
        "pools",
        r#"{pools: [{name: string, platform?: "android"|"ios", warm_min?: number, max?: number|null, idle_ttl_s?: number, max_uses?: number,
            park?: boolean, quarantine_after?: number, candidates?: [string], requirements?: object|null, reset?: string, draining?: boolean, verdict?: "admit"|"hold"|"backoff", held_by?: string|null,
            members?: [{id: string, state: "creating"|"warming"|"idle"|"assigned"|"resetting"|"quarantined"|"destroying",
            platform: "android"|"ios", uses: number, idle_since_s: number, parked: boolean, lost: boolean, failures: number, created: boolean}],
            next?: [{action: "boot"|"park"|"unpark"|"shutdown"|"retire"|"replace", count?: number, id?: string, reason?: string}],
            error?: string}]}"#,
    ),
    (
        "pool_run",
        r#"{passes: [{pool: string, verdict?: "admit"|"hold"|"backoff", held_by?: string, actions?: [object], created?: [string], booted?: [string],
            failed?: [{device: string, error: string}], quarantined?: [string], removed?: [string], errors?: [string], error?: string}]}"#,
    ),
    ("pool_set", r#"{name: string, created: boolean, path: string, pool: {platform: "android"|"ios", candidates: [string], warm_min: number, max?: number, idle_ttl_s: number, max_uses: number, park: boolean, quarantine_after: number, reset: string, requirements?: object}}"#),
    ("pool_drain", r#"{name: string, draining: boolean, drained: [string], assigned: [string], quarantined: [string], cleanup_pending: [string], errors: [string]}"#),
    ("pool_delete", r#"{name: string, shut_down: [string], deleted: [string], removed: [string]}"#),
    (
        "requirement_resolve",
        r#"{requirement?: object, matches: [{device: string, booted: boolean, held: boolean, hardware?: string, form_factor?: string, runtime?: string, api_level?: number}],
            device?: string, create?: {hardware?: string, form_factor?: string, runtime?: string, api_level?: number, clone_of?: string},
            runtimes?: [{runtime: string, release?: string, api_level?: number}],
            refusal?: {code: string, message: string, retryable: boolean, retry_after_ms?: number}}"#,
    ),
    (
        "session_open",
        r#"{session: string, state: "open", device: string, platform: "android"|"ios", owner: string, admission: "reuse"|"create",
            requirement: object, lease: {owner: string}, liveness: {one_shot: boolean, idle_s: number, heartbeat_s?: number, owner_gone_s?: number}, receipt: {session: string, profile: string, acquisition?: object, release?: object}, created?: boolean, installed?: [string], label?: string, system_alert_policy?: object, artifacts?: object, replayed?: boolean,
            mcp?: {url: string, token_file?: string, token?: string}}"#,
    ),
    (
        "session_close",
        r#"{session: string, state: "closed"|"failed", device: string, platform: "android"|"ios", owner: string, admission: "reuse"|"create", requirement: object,
            lease: {owner: string}, liveness: {one_shot: boolean, idle_s: number, heartbeat_s?: number, owner_gone_s?: number}, receipt: object, released: boolean, reset: boolean, clean: boolean, close_reason: string, reset_error?: string,
            reset_left?: object, uninstalled?: [string], cleared?: [string], failed?: [{step: string, target: string, error: string}], files_removed?: [string]|null, reset_reason?: "no_baseline"|"baseline_mismatch"|"reset_failed"|"reset_incomplete"|"device_gone"|"remote", already_closed?: boolean, label?: string, system_alert_policy?: object, created?: boolean, installed?: [string]}"#,
    ),
    (
        "session_status",
        r#"{session: string, state: "open"|"closed"|"failed", device: string, platform: "android"|"ios", owner: string,
            admission?: "reuse"|"create", requirement: object, lease: {owner: string}, liveness: {one_shot: boolean, idle_s: number, heartbeat_s?: number, owner_gone_s?: number}, receipt: object, close_reason?: string, label?: string, system_alert_policy?: object,
            released?: boolean, reset?: boolean, clean?: boolean, reset_reason?: "no_baseline"|"baseline_mismatch"|"reset_failed"|"reset_incomplete"|"device_gone"|"remote", reset_error?: string, reset_left?: object, uninstalled?: [string], cleared?: [string], failed?: [{step: string, target: string, error: string}], files_removed?: [string]|null}|{state: "opening"}"#,
    ),
    (
        "session_watch",
        r#"{cursor: string, more?: boolean, missed_possible?: boolean, events: [{event: "opened"|"closed"|"lapsed"|"device_lost"|"recovered", at_ms: number, session: string,
            device: string, platform: "android"|"ios", owner: string, label?: string, reason?: string, clean?: boolean, reset_reason?: string}]}"#,
    ),
    (
        "sessions",
        r#"{sessions: [{session: string, state: "open"|"closed"|"failed", device: string, platform: "android"|"ios", owner: string,
            admission?: "reuse"|"create", requirement: object, lease: {owner: string}, liveness: {one_shot: boolean, idle_s: number, heartbeat_s?: number, owner_gone_s?: number}, receipt: object, close_reason?: string, label?: string, system_alert_policy?: object,
            released?: boolean, reset?: boolean, clean?: boolean, reset_reason?: "no_baseline"|"baseline_mismatch"|"reset_failed"|"reset_incomplete"|"device_gone"|"remote", reset_error?: string, reset_left?: object, uninstalled?: [string], cleared?: [string], failed?: [{step: string, target: string, error: string}], files_removed?: [string]|null}]}"#,
    ),
    (
        "device_incidents",
        r#"{incidents: [{id: string, observed_at_ms: number, updated_at_ms: number, device: string, avd_name?: string,
            detection: "watched_process_exit"|"discovery_miss"|"adb_transport_failure"|"adb_server_reset"|"serial_reuse",
            process_exit?: {code: number|null, signal?: string}, output_tail?: string, output_unavailable?: "adopted", last_adb_state?: string,
            last_frame?: string, session?: {session: string, state: "recovering"|"active"|"awaiting_device"|"released", last_heartbeat_ms: number,
            has_received_heartbeat: boolean, heartbeat_timeout_ms: number}, replacement_device?: string,
            recovery: {policy: {on_loss: boolean, max_attempts: number}, attempts: [{attempt: number, outcome: "failed"|"succeeded"}],
            outcome?: "recovered"|"exhausted"|"not_attempted"}}], note?: string}"#,
    ),
    ("session_heartbeat", "{session: string}"),
    ("session_token", "{session: string, device: string, tools: [string], dropped: [string], ttl_s?: number, mcp: {url: string, token_file: string, token?: string}}"),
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
        "{text: string, segments: [{start_ms: number, end_ms: number, text: string}], model: string, language: string|null, path: string,
            duration_ms: number, sample_rate: number, elapsed_ms: number}",
    ),
    ("audio_synthesize", r#"{path: string, duration_ms: number, engine: "espeak-ng", voice: string, rate: number, cached: boolean}"#),
    (
        "audio_wait",
        r#"{matched: boolean, until: "sound"|"silence"|"tone", waited_ms: number, at_ms: number|null, duration_ms: number|null,
            rms_dbfs: number, loudest_dbfs: number, peak: number, peak_dbfs: number, peak_hz: number|null, threshold_dbfs: number,
            min_ms: number, warning: string|null, device: string, platform: "android"|"ios"}"#,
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
        r#"{device: string, count: number, shapes: [{type: "rect"|"circle"|"hand_drawn_circle"|"label", bounds: {x: number, y: number, width: number,
            height: number, source_width?: number, source_height?: number}, color?: string, stroke_width?: number, seed?: number, text?: string}],
            ttl_ms: number, expires_in_ms: number, backend_used: "native"}"#,
    ),
    ("network_env", "{*: string}"),
    ("console", "[string]"),
    ("battery", "{level: number, ac: boolean, status: string, health: string, present: boolean}"),
    ("cellular", "{voice: string|null, data: string|null, rssi?: number}"),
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
    ("prototype_launch", "{pid: number, prototype: {port: number, token: string, agent_version: string, protocol_version: number, capabilities: [string], app_instance_id?: string}, backend_used: string}"),
    (
        "ctrlproxy",
        r#"{backend_used: "native"|"stock", fallback_reason?: string, installed?: boolean|null|[string], running?: boolean,
            port?: number|null, ws_url?: string|null, pid?: number|null, device_id?: string|null, runner_bundle_id?: string|null,
            host_bundle_id?: string|null, adopted?: boolean, waited_ms?: number, log?: string|null, stopped?: boolean,
            starting?: boolean, was_starting?: boolean, action?: "install"|"enable"|"status"|"remove",
            state?: "missing"|"installed"|"enabled"|"bound"|"answering"|"version_mismatch", version_name?: string|null,
            version_code?: number|null, version_mismatch?: boolean, enabled?: boolean, bound?: boolean, answering?: boolean,
            services?: [string], services_before?: [string], probe_port?: number|null, supported_commands?: number|null, probe_error?: string|null,
            changed?: boolean, disabled?: boolean, uninstalled?: boolean, apk?: string}"#,
    ),
    (
        "motion_trace",
        r#"{sensors: [string], interval_ms: number, duration_ms: number, samples: [{t_ms: number, sensor: string, values: [number]}]}
            | {samples: number, sensors: [string], duration_ms: number, restored: boolean}"#,
    ),
    (
        "memory",
        r#"{host_rss_bytes: number|null, guest_ram_resident_bytes: number|null, balloon: "none"|"waiting"|"no_driver"|"active", reporting: boolean, balloon_bytes: number,
            target_bytes: number, reported_bytes: number, released_bytes: number,
            guest: {total_bytes: number|null, free_bytes: number|null, available_bytes: number|null, caches_bytes: number|null}}"#,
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
         duration?: number|null, orientation?: string|null, seconds?: number}",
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
    ("car_start", "{pid: number, serial: string, forward_port: number, forward: string, redir_fallback?: string, resolution: string, dpi: number, input: string, headless: boolean, handshake: string, server_restarted: boolean, steps: [string]}"),
    ("car_prepare", "{package: string, version: string, files: [string], missing: [{kind: string, wanted: string}], steps: [{step: string, status: string, detail: string}], backend_used?: string, fallback_reason?: string}"),
    ("car_stop", "{pid: number, was_running: boolean, forward_removed: boolean}"),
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
                ty @ ("null" | "string" | "number" | "boolean" | "object") => Ok(json!({"type": ty})),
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

/// Whether `value` satisfies `schema`, for the keywords [`output_schema`] writes (`type`, `enum`,
/// `anyOf`, `properties`, `additionalProperties`, `required`, `items`): what an MCP client checks a result against.
#[cfg(test)]
pub(crate) fn conforms(schema: &Value, value: &Value) -> bool {
    if let Some(any) = schema.get("anyOf").and_then(Value::as_array) {
        return any.iter().any(|s| conforms(s, value));
    }
    if let Some(options) = schema.get("enum").and_then(Value::as_array) {
        return options.contains(value);
    }
    let kind_ok = |kind: &str| match kind {
        "null" => value.is_null(),
        "string" => value.is_string(),
        "number" | "integer" => value.is_number(),
        "boolean" => value.is_boolean(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        _ => true,
    };
    let typed = match schema.get("type") {
        Some(Value::String(k)) => kind_ok(k),
        Some(Value::Array(ks)) => ks.iter().filter_map(Value::as_str).any(kind_ok),
        _ => true,
    };
    if !typed {
        return false;
    }
    if let Some(obj) = value.as_object() {
        let props = schema.get("properties").and_then(Value::as_object);
        if let Some(req) = schema.get("required").and_then(Value::as_array)
            && !req.iter().filter_map(Value::as_str).all(|k| obj.contains_key(k))
        {
            return false;
        }
        if let Some(props) = props
            && !obj.iter().all(|(k, v)| props.get(k).is_none_or(|s| conforms(s, v)))
        {
            return false;
        }
        if let Some(rest) = schema.get("additionalProperties").filter(|s| s.is_object())
            && !obj.iter().filter(|(k, _)| props.is_none_or(|p| !p.contains_key(*k))).all(|(_, v)| conforms(rest, v))
        {
            return false;
        }
    }
    match (value.as_array(), schema.get("items")) {
        (Some(items), Some(s)) => items.iter().all(|v| conforms(s, v)),
        _ => true,
    }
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
            parse(r#"{a: number, b?: string|null, "1s": "x"|"y"}"#),
            Ok(json!({"type": "object", "properties": {
                "a": {"type": "number"}, "b": {"type": ["string", "null"]}, "1s": {"type": "string", "enum": ["x", "y"]}},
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
