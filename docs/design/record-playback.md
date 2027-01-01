# Record and play back a device

Epic [#1031](https://github.com/auto-mobile-oss/simee/issues/1031). Research:
[research/record-playback.md](../research/record-playback.md) (what simee captures today, prior
art, the open questions). This is the design that research led to, kept as it was decided. What a
recording's files hold today is in [recording-format.md](../recording-format.md), and where the two
differ that page is right.

Statements about simee's code come from reading it at `5f7b40e`. A number marked *(unmeasured)* is
arithmetic or an estimate; AGENTS.md's rule applies: it is not published, and
[Measure before default](#measure-before-the-ring-is-on-by-default) lists what must be measured
first.

## Owner decisions (fixed, #1031)

1. Playback **re-renders** a recording. It does not re-drive a live device.
2. The user scrubs from the **Logs, Network and Events panes**; selecting a row seeks, and every
   pane follows the playhead.
3. Video is recorded live as **hardware H.264 segments**; on save or stop it is transcoded in the
   background, at low priority, to **VP9 WebM**, and the WebM is what is kept.
4. **One directory per recording.**
5. Tracks: video and device audio; input; device events; logs; network; **CPU, memory and frame
   stats**; markers; **Perfetto and xctrace attachments** placed on the timeline.
6. A **record button on the device canvas**.
7. An **always-on 60 s ring**, saved on demand, **off by default until measured**.

Everything below serves these. Where the research proposed something else (fMP4 as the final
container, re-driving), the owner's decision wins and the research note is the history.

## Ownership: one owner process per device

`simee serve`, `simee mcp`, the desktop and each CLI call run methods in **their own process**
(`sim_api::forwards` sends a command to a matching server and otherwise runs it in the caller;
`IN_CALLER` methods never forward). A recorder is a live encoder subscription, in-memory ring and
open files, so it cannot live "in the process" without a rule for who that is. Otherwise a ring the
desktop armed could not be saved by an agent, two front ends would run two encoders, and a CLI
that is stopped with Ctrl-C would leave nobody to transcode.

**Rule: a device has at most one recorder owner, and every other process talks to it.**

- **The lock.** The owner holds an exclusive `File::lock` on `recordings/<device>/owner.lock` for as
  long as it records or rings, and writes `owner.json` (`pid`, start time, socket path, build).
  A process that wants to start a take or a ring tries the lock: it gets it and becomes the owner,
  or it finds `owner.json` and is a client. A dead owner's lock is released by the OS; a stale
  `owner.json` with no lock is ignored.
- **The socket.** The owner serves the existing JSON-lines API transport (`sim-api`'s
  `transport.rs`, same owner-only rules, a short path under the state dir for `SUN_LEN`) at
  `recordings/<device>/owner.sock`, answering the `record_*` methods and one internal
  `record_feed` call (below).
- **Which methods run where.** `record_start`, `record_ring`, `record_stop`, `record_save`,
  `record_mark` and `record_status` are **not** in `IN_CALLER` and **do not use the server
  forwarding path**: they always resolve the owner through the lock. A caller that is the owner runs
  them locally; any other process sends them to `owner.sock`; with no owner, `record_start` makes the caller the owner. A
  **take** a short-lived caller starts is stopped when it exits (the foreground CLI blocks until
  Ctrl-C; `simee mcp` has the lease). A **ring is never owned by a short-lived process**: a
  `record_ring` from a one-shot CLI call or from `simee mcp` must reach a long-lived owner (`simee
  serve` or the desktop, found through `owner.json` or a matching server), and with none it is
  **refused** with `a ring needs a long-lived process: run \`simee serve\``. The one-shot caller
  never becomes an owner that then exits and silently drops the ring.
  `recordings`, `recording`, `recording_events`, `recording_frame`, `recording_attach` and
  `recording_export` read and write **files**, so they run in the caller and need no owner (a live
  recording is readable while it is written: tracks are append-only). `recording_delete` of a
  recording an owner is writing is sent to the owner and refused.
- **Foreground CLI.** `simee record start` is the owner for its take. On Ctrl-C it stops the take
  (manifest `complete`, `video.state: "segments"`), and then, if no transcode worker holds the lock
  below, starts one as a detached child (own session, background priority) that drains the queue and
  exits; the CLI does not wait for it. `--detach` instead asks a long-lived front end: it forwards
  to a matching `simee serve`/desktop if one runs, else it is refused with the command to start one
  (a recording nobody owns would die with the CLI).
- **Encoders.** The hub registry is per process, so "one encoder per device" holds because only the
  owner subscribes to a device's hub for recording. A `stream_start` in a **different** process from
  the owner runs its own hub and encoder (a second encode): the share applies within a process. The
  answer says `shared: false, reason: "recorder in another process"`. Running streams and
  recorders from one long-lived process is the supported way to get one encode; `simee serve` is
  that process on a farm.
- **Flows.** The capture proxy is a thread of the process that ran `network_shape` or
  `network_inspect` (they are `IN_CALLER`), so its flows exist only there. That process, on seeing
  a recorder owner for the device (`owner.json`), pushes each completed flow to the owner with
  `record_feed {device, track: "network", line}` over `owner.sock` (a bounded queue; a full queue
  drops the oldest and counts it as `gap:network`), or appends straight to the recorder's sink when
  it is the owner. A recorder started after the proxy picks up the same way at the proxy's next flow.
  Without a proxy the track is the socket rows, which the owner reads itself.
- **Events and input from any process.** The dispatcher hook (`methods::dispatch`) runs in whatever
  process executed the call: the desktop, `simee mcp`, `simee serve`, a CLI that did not forward. It
  therefore does not append to a process-local recorder: it asks `OwnerCache::route(device)` (one
  atomic load when no `owner.json` exists for the device, else a cached lookup refreshed when the
  file changes) and either appends through the local `TrackSink` (this process owns it) or sends
  `record_feed {device, track: "events", line}` to `owner.sock`, with the same bounded queue and
  `gap:events` warning as flows. `note_input` takes the same route. An event stamped in another process
  carries `mono_ns()` from there, which is the same host clock.
- **Manifest writes.** Many processes rewrite `manifest.json`: `recording_attach`, `recording {keep}`,
  the perf auto-attach, the transcode commit, quota pruning, the owner's own state changes. All of
  them go through `RecordingStore::update(id, |m| ...)`: take the recording's `manifest.lock`
  (`File::lock`), **re-read** the manifest, apply the closure to the fresh copy, write
  atomically, release. No writer holds a copy across a slow step. The transcode commit therefore
  sets `video.state: "webm"` through `update` *before* it deletes `video/`, and a concurrent writer
  that started earlier cannot bring `segments` back, because it never writes a stale copy. A test
  must cover that lost update.
- **Leases.** Only a take's holder renews its lease. `record_start` returns a random `lease_token`
  (kept in the owner's memory); `record_status {id, lease_token}` renews, and `record_status` with
  `device`, or with an `id` and no token (the desktop's 1 Hz feed, any other reader), reads and never
  renews. An abandoned take therefore ends when its holder stops asking, whoever else polls.
- **Audio.** The recorder's owner starts its **own** capture (iOS: a second `sim-audio` tap
  helper, independent of `audio_capture_*`, which belong to their caller; Android: reads emu's tee
  file, which any process can). A user's `audio_capture_start` and a recording can run together.
- **Ring survives its owner?** No: it is memory. When the owner exits the ring is gone and
  `record_status` from anywhere says `ring: off`. An owner's SIGINT/SIGTERM saves nothing
  implicitly; the desktop asks on quit when a ring holds data.

### One transcode queue per host

The queue **is the directories**: any recording whose `video.state` is `segments` or
`transcoding` is pending. A transcode worker (in a long-lived front end, or the detached child above)
takes an exclusive lock on `recordings/transcode.lock` before it starts a job and holds it while
the queue is non-empty; a process that cannot get it leaves the queue to the holder. So there is one
job at a time per host, whichever process asked. The worker rescans after each job, so a recording
saved while it ran is picked up. **At startup, every long-lived front end scans for `segments` as
well as `transcoding`** (a `transcoding` one is a crash; a `segments` one is a recording whose
owner stopped without a worker) and starts a worker if the lock is free. A recording with
`transcode: "off"` is `video.state: "segments"` permanently and carries `transcode_off: true`, so
it is not requeued.

### Retention and quota

- **Quota.** `recordings/` has a per-host byte quota (default 10 GiB; `SIMEE_RECORDINGS_QUOTA`,
  and `farm_status` shows use). Each recording has `keep` in its manifest: **true** for takes
  (`origin.kind: "manual"`), **false** for `ring_save` and `trigger` clips. Whenever a recording is
  created or finishes, the owner prunes `keep: false` recordings oldest first until under quota;
  it never prunes a running, transcoding or held one, and never deletes a `keep: true` recording on its
  own: if still over quota, `record_start`, `record_ring`'s saves and `record_save` fail with
  `quota: <used> of <limit>; delete a recording or raise SIMEE_RECORDINGS_QUOTA`. `recording
  {id, keep}` (a Set when `keep` is given) pins or unpins one.
- **Holds** (#6298, `sim_recording::recording::hold`; `recording_hold`, `recording_release`, `record_start {hold_s}`). simee promises no retention: whoever
  wants a recording for longer copies it. A hold is what lets the copy finish. It is a random id with a label, lasts
  1 hour unless the client says otherwise and 7 days at most, and can be renewed. On a take that still runs its time
  counts from the end of the take. Several clients can hold one recording. Only who takes a hold is told its id, which
  is what releases it: everyone else sees its label and end.
  - Under a hold the recording isn't pruned, `reclaim` passes it over, and `recording_delete` is refused with the
    hold's label and end, unless `force` is true. A transcode runs and commits, but `video/` and `audio/` stay. They go with the last
    release, or once the hold has ended at the next prune or the next start of a transcode worker, which also
    remove what a crash between the commit and the removal left.
  - A hold keeps files from being removed, not from being replaced by a newer version: the WebM when a retry gets its
    sound in, a client's track that is imported again. The listing then gives the file another version.
  - A hold and a removal can't cross: both happen under `manifest.lock`, where the files are renamed to a hidden
    `.gone-*` name before they are deleted. A hold that was granted finds all the segments, or a manifest that names the WebM.
  - `hold.json` is apart from the manifest, whose sealed bytes a hold must not change. Its times are wall time: set
    back, the clock doesn't make a hold longer than its length from then on; set forward, it ends holds early. A damaged
    file counts as one hold of 7 days from its last change. On a full disk a release changes one byte of the file in place,
    and so does the end of a hold: the file then stays until a look at the holds can write it and log that end.
  - A take whose process died has ended: `storage` and `reclaim` mark a held one `partial`, as `recordings` does, so that
    its holds run out.
  - Held bytes count toward the quota. A take refused for it is told how many bytes only holds keep.
  - An older simee on the same host doesn't know of holds and may prune a held recording.
- **Backlog bound.** Segments awaiting a transcode count toward the quota and have their own
  ceiling (default 4 GiB). Over it, new takes and saves are refused with `transcode backlog: N
  recordings (X GiB) waiting; the worker runs at background priority`. Nothing is dropped
  silently, and nothing queues unbounded.

## 1. Directory layout

The files as they are written now, field by field, are in [recording-format.md](../recording-format.md).

A recording lives next to the perf store's `records/` and `series/`, under
`recordings/<device>/<id>/`, made by the same `private_dir` / `private_file` helpers (0700 / 0600;
`sim_core::perf::mod.rs`). `<device>` is the udid or AVD name as in the perf store (`valid_device`);
`<id>` is `rec-<UTC yyyymmddThhmmss>-<4 hex>`, so a directory listing sorts by time.

```text
recordings/<device>/<id>/
  manifest.json            versioned; the one file a reader opens first
  video/                   live H.264, until the WebM is committed
    init.mp4                 ftyp + moov with avcC, written at the first IDR
    seg-000000.m4s ...       one moof+mdat per segment, 2 s, two 1 s GOPs
    index.jsonl              {"seq","t_ns","end_ns","bytes","idr_t_ns":[...]} per sealed segment
  video.webm               VP9 (+ Opus) WebM with Cues; replaces video/ and audio/ when committed
  audio/                   live PCM, only when audio is on
    seg-000000.pcm           s16le 48 kHz stereo, aligned to video segment starts
    index.jsonl              {"seq","t_ns","samples"}: a gap is a missing t, never silence made up
  events.jsonl             input, device, app and marker events, one JSON object per line
  events.idx               seek index over events.jsonl
  logs/<source>.jsonl      one file per source: logcat, unified-log, console
  logs/<source>.idx
  network/flows.jsonl      one line per flow (start, end, status, sizes, redaction-ready headers)
  network/flows.idx
  network/bodies/<flow>.bin   only when the recording asked for bodies
  perf/samples.jsonl       {"t","m":"cpu.pct","v":12.5}: the perf store's window, copied in
  perf/samples.idx
  device_state.jsonl       how the device was held: one full state per change (below)
  device_state.idx
  attachments/<file>       a Perfetto trace, an xctrace bundle, an hprof; one entry each in the manifest
  files.jsonl              which files are sealed, with sizes and checksums; not part of a copy
  hold.json                who is copying the recording now; not part of a copy
```

- **Why one directory, plain files.** The owner asked for it, a crash leaves every file readable
  (all appends; a torn last line is skipped, as `records/index.jsonl` already does), `rm -r` is
  delete, and a tarball is export. A reader never needs the manifest to be final to open the video.
- **Why separate per-track files.** The Logs, Network and Events panes each read their own track
  for a time range without scanning the others.
- **JSON-lines for events** over Perfetto protobuf (a writer plus bookkeeping for no gain; Perfetto
  is an *export*) and over the perf store's Gorilla blocks (numeric series only).
  `perf/samples.jsonl` is a copy, not a replacement: the perf store keeps its own retention, and a
  recording must outlive it.
- **Device state** (`device_state.jsonl`, #6295; read from Android foldables and the iPhone Duo). Each line is the whole
  state, so one row answers "how was it at `t`":
  `{"t":1100000000,"angle":9.0,"display":"outer","moving":true,"posture":"closed","rotation":0,"screen":"on","src":{"angle":"console","display":"console"}}`.
  - `angle` is the hinge in degrees, 0 closed and 180 flat. `posture` is `closed`, `half_open`,
    `open`, `flipped`, `tent` or `unknown`, and `state` the device's own name for it. `display` is
    `outer`, `inner` or `both`, `rotation` is in degrees, `screen` is `on`, `off` or `locked`.
  - `src` says where the angle and the display were read. An angle from `lit` is inferred from the
    lit screen, so it is only closed or open. A field the device doesn't say is absent.
  - A row is written on a change, and at most ten a second when only the angle changes. A row with
    `moving` holds until the hinge rests: a reader draws the angle to the next row as a straight line.
    A reading is not claimed for the times between.
  - A row of `{"t":…,"unknown":true}` says the device couldn't be read from there to the next row.
    The recording then warns `gap:device_state`. Where only the screen or the rotation couldn't be read, rows keep
    the last known one and the recording warns `stale:device_state`.
  - The same source says the device's two screens (`device.displays`), whose shapes name the video's pictures.
- **`device.external`** is true for a recording of an iOS simulator's external display (`record_start {display: external}`, #6423). Its
  events are still the device's: their points are on its own screen, not on the one in the video.
  - A stock take has the screens and no track. `screenrecord`'s first frame is put at 0, however long after the
    recording's start it was drawn, and the time between two of its files is left out, so the video isn't on
    the recording clock and nothing measures by how much. It also fits both screens into one size.
  - The first row may come a moment after `t` 0. A ring's save starts with the state in force.
  - In 3D (`sim_body::scene::glasses`) the body's hinge takes the track's angle, and each screen has
    its own picture: the live one its frame at `t`, the other its last one, fading as the hinge
    reaches the end where that screen is off. `sim_body::screen_hold::Replay` names the frames: a
    black frame during a posture change gives way to the one before it, and a screen that is off is dark.
    `scene_record` and `scene_render` of a recording draw it so (`sim-api`'s `scene_fold`). A recording
    without the track or without `video.pictures`, or whose pictures don't say their screen, is one picture on the body.
- **Seek index** (`*.idx`): fixed 16-byte little-endian entries `(t_ns: i64, byte_offset: u64)`,
  appended every 256 lines or 1 s of recording time, whichever comes first. A reader binary-searches
  `t_ns`, seeks, and reads forward. A torn tail entry is ignored, and the index is rebuilt by one
  scan if it is missing or shorter than the data implies.
- **Event line**: `{"t": ns, "d"?: ns, "track": "input|device|app|marker", "type": "tap",
  "src": "api|desktop|display|guest|mcp", "args": {...}, "ok"?: bool}`. `d` is the call's span,
  so a `swipe` is a range. `guest` is a change the device made itself: Android's `EMUO` rotation
  records, read by a display connection the owner holds while it records the device (#1344). `args` are raw locally and redacted on export ([section 8](#8-redaction)).
- **Copying a recording** (#6298, `sim_recording::recording::files`, listed by `recording_files`; the copy loop is in
  [recording-format.md](../recording-format.md#copying-a-recording)): `files.jsonl` gets a line for each
  file that is written and won't change: a sound segment as it closes, an attachment, the tracks and logs
  after the stop, the video once in its final form (`video.webm`, or the segments where no transcode will
  come), and the manifest last. With `transcode: "off"` the segments are that form from the start, so each gets its line
  as it closes, and `video.pictures` is kept current for whoever copies them; a manifest rebuilt from the files
  then says `transcode_off`, so no worker takes them. A WebM whose sound couldn't be read is final as it is, and gets a new
  version if a later try gets the sound in. While it records, the tracks and logs are listed with the length that won't
  change, so a copy only ever adds to them. `perf/samples.jsonl` can be copied too, but the stop may replace
  it to fill its gaps: copy it again when it is sealed. So can the manifest, and a copy cut short that has
  it opens as `partial` with its device and clock. A file that is replaced (a client's track imported again)
  gets a new `version`: what was copied of the old one is dropped, not added to. A file the host can't read
  is named as `unreadable` and not waited for: the rest is complete without it. The files are raw: they hold typed text, URLs and
  headers that only an export redacts.
- **Log line**: `{"t": ns, "src_t"?: ns, "lvl": "E", "tag": "...", "pid": 1, "msg": "..."}`.
  `src_t` is the source's own stamp, kept so a mapping can be redone.
- **Flow line**: `{"t": ns, "end": ns, "method", "url", "status", "bytes_in", "bytes_out",
  "ttfb_ms", "headers": {...}}`, a subset of the `network_flows` row.

### The manifest

`manifest.json` is rewritten atomically (`replace_file`) at start, at each state change and at
stop. `schema_version` is 1; a reader refuses a higher version and says which simee wrote it.

```json
{
  "schema_version": 1,
  "id": "rec-20261130T121500-a3f9",
  "simee_version": "0.x.y",
  "device": {"id": "<udid|avd>", "name": "Pixel 9", "platform": "android",
             "form_factor": "phone", "sub_platform": "aosp", "runtime": "android-36",
             "screen": {"width": 1080, "height": 2400, "scale": 2.625}},
  "state": "complete",
  "origin": {"kind": "manual", "reason": null},
  "span": {"t0_ns": 0, "t1_ns": 61230000000},
  "clock": {
    "base": "host-monotonic",
    "source": "CLOCK_UPTIME_RAW",
    "origin_mono_ns": 912345678901234,
    "origin_unix_ns": 1795000000000000000,
    "snapshots": [{"mono_ns": 912345678901234, "unix_ns": 1795000000000000000}],
    "guest": {"kind": "adb-pair",
              "monotonic_pair": {"guest_ns": 5300000000, "host_mono_ns": 912350000000000,
                                 "bracket_ns": 800000, "reads": 8},
              "vtimer": {"offset_ticks": 123456789, "cntfrq_hz": 24000000,
                         "timebase": {"numer": 125, "denom": 3}}}
  },
  "video": {"state": "webm", "codec": "vp9", "file": "video.webm", "width": 1280, "height": 576,
            "max_size": 1280, "max_size_requested": 1280, "offset_ns": 33000000, "tfdt_base_ns": 0,
            "fps_max": 30, "keyframe_interval_ms": 1000, "bytes": 4100000,
            "shared_encoder": false, "transcode": {"preset": "size", "tool": "ffmpeg 7.1", "seconds": 38}},
  "audio": {"state": "webm", "codec": "opus", "bitrate_bps": 48000, "offset_ms": 55},
  "tracks": {
    "events": {"file": "events.jsonl", "count": 412},
    "logs": [{"source": "logcat", "file": "logs/logcat.jsonl", "count": 51230, "clock": "guest-monotonic"}],
    "network": {"file": "network/flows.jsonl", "count": 87, "bodies": false},
    "perf": {"file": "perf/samples.jsonl", "metrics": ["cpu.pct", "mem.footprint", "frames.fps", "frames.long"]}
  },
  "attachments": [{"name": "trace.perfetto", "path": "attachments/trace.perfetto", "kind": "perfetto",
                   "t0_ns": 4000000000, "t1_ns": 19000000000, "record_id": "<perf record id>"}],
  "markers": 3,
  "redaction": {"state": "raw", "rules": 1},
  "warnings": []
}
```

- **`state`**: `recording` (live), `finalizing` (stop seen, files closing), `complete`, `partial`
  (found `recording` after a crash; the tracks read as far as they go). `video.state` is `segments`
  (H.264, playable), `transcoding`, `webm`, or `failed` (segments kept, `warnings` says why).
- **`origin.kind`**: `manual` (record button / `record_start`), `ring_save`, `trigger` (a budget
  breach or crash seen in logs, later).
- **`span`** and every `t` in the track files are **nanoseconds from `clock.origin_mono_ns`**, so
  all are non-negative and readable without the manifest's clock section. For a ring save the origin
  is the start of the oldest retained segment.
- **Attachments** carry `t0_ns`/`t1_ns`: a Perfetto or xctrace capture placed on the timeline as a
  range track. `record_id` links to the perf store's record when one exists, so opening it in
  Perfetto or Instruments uses `perf_record_open`. `source` says what made it: a `signposts`
  collection's intervals are drawn by the Perfetto export too (#3305), a track per process.
- **Markers** are events with `track: "marker"` (`{"type":"marker","args":{"label":...}}`), so
  they seek and scroll like any event; `markers` is only their count for listings. Deleting one
  appends `{"type":"marker_delete","args":{"of":<t>}}`; the file stays append-only.
- **`warnings`**: machine-readable strings (`clock_skew:logcat`, `video_unredacted`,
  `transcode_failed`, `gap:video:12.0-13.5`), shown by `recording`.

## 2. One clock

**The recording clock is the host's monotonic clock in nanoseconds**, the rest read as offsets from
`origin_mono_ns`. On macOS the raw source is `CLOCK_UPTIME_RAW`, which is `mach_absolute_time()`
converted by `mach_timebase_info`; on Linux it is `CLOCK_MONOTONIC`. It is the right base because
emu's guest counter is derived from it (below), iOS simulator processes are host processes, and
`Instant` already stamps frames.

*One helper, `sim_core::clock::mono_ns()`*, reads the raw clock as an integer, because `Instant`
is opaque across processes (emu is a separate process). It must not add `unsafe` to `sim-core`:
use rustix's `clock_gettime` if it exposes `CLOCK_UPTIME_RAW` on Darwin (**check first**; macOS's
`CLOCK_MONOTONIC` advances during sleep and is not `mach_absolute_time`). If it does not, the
reader goes in `emu-hvf`'s `host` module, which AGENTS.md already allows `unsafe` for and which
builds on every unix host. `Instant`-stamped frames convert with one `(Instant, mono_ns)` pair
read together at the encoder's start: `mono = base + (instant - base_instant)`.

| Source | Own clock | Mapping onto the recording clock | Error |
| --- | --- | --- | --- |
| Encoded video frames | `Instant` of capture (`PtsClock` origin) | the start pair above | sub-ms; arrival, not guest present time (below) |
| Android frames from emu | host arrival of the `EMUF`/`EMUS` record | host `mono_ns` at arrival | display-server latency, a few ms *(unmeasured)* |
| Android guest `CLOCK_MONOTONIC` (logcat `-v monotonic,usec`, `getevent -t`, Perfetto BOOTTIME) | kernel's own zero | **`kind: "adb-pair"` on every host and backend** (HVF, KVM, container, software): read the guest's monotonic clock over adb **N = 8 times**, each bracketed by host reads before and after, and keep the pair with the **smallest bracket**. The rate is the counter's, so one pair maps everything; the pair is repeated at stop | `bracket_ns / 2`. An adb round trip is tens of ms *(unmeasured)*, so the minimum of 8 is what makes it a few ms; the benchmark reports the achieved bracket per host. Logs and Perfetto are therefore good to a few ms, not µs |
| Android guest counter (`CNTVCT`), **an optional refinement on HVF only** | emu sets `hv_vcpu_set_vtimer_offset(mach_absolute_time())` at vCPU start, so `host_ticks = CNTVCT + offset` | emu publishes `vtimer.offset_ticks`, `cntfrq_hz` and the timebase (the running-instance file). With it, a guest counter reading maps exactly, and the adb pair's offset is *checked* against it (a disagreement over 1 ms is a `clock_skew:guest` warning, and the exact value wins). **KVM has no equivalent offset code** and does not publish one; its recordings rely on the adb pair alone | exact where present, else as above |
| Guest suspend | BOOTTIME vs MONOTONIC differ | recorded as a `device` event if seen (`getprop` boot clocks); not expected on an emulator | recorded, not corrected |
| logcat (Android) | guest monotonic via `-v monotonic,usec`; the line's batch also gets a host arrival stamp | the pair above; if `|mapped - arrival|` exceeds 2 s the file is stamped on arrival and `clock_skew:logcat` is a warning | per above |
| iOS unified log | `machTimestamp` (host `mach_absolute_time` ticks) in `log stream --style ndjson` *(to verify per runtime)*; else the compact style's wall time | machTimestamp: exact, same clock; wall time: the wall-to-monotonic rule below | 0, or the snapshot interval's slew |
| iOS HID, Android display lines | when simee sends | `mono_ns()` at the call; `d` is its return | µs |
| Network flows | `started_ms` Unix ms plus `Instant` durations (`sim-netshape/capture.rs`) | **change the capture to stamp `mono_ns` on the exchange's start**; for flows already captured, the wall rule | exact, or the slew |
| Perf store series | Unix ms (`perf/`) | the wall rule at save; `frames.*` samples already carry host monotonic ns | the slew |
| Perfetto, xctrace attachments | BOOTTIME / host ticks | Android: the guest-monotonic pair, plus the BOOTTIME-MONOTONIC delta from the trace's own `ClockSnapshot`; iOS: host ticks, exact. Each attachment stores its own `t0_ns`/`t1_ns` placed by this mapping | per source |

**Wall to monotonic.** `clock.snapshots` holds `(mono_ns, unix_ns)` pairs read together: one at
start, one every 60 s, one at stop. For a wall time `w`, take the latest snapshot at or before it:
`mono = snap.mono_ns + (w - snap.unix_ns)`. An NTP slew then appears as a step between snapshots
and is bounded by one minute's worth of slew; no guess is made across a gap. The same table
converts back for display (a wall clock in the log pane). **A snapshot is also taken when the gap
jumps**: the recorder samples `unix_ns - mono_ns` once a second, and when it differs from the last
snapshot's by more than 50 ms (the host slept, with `CLOCK_UPTIME_RAW` stopping while the wall clock
ran on, or the clock was stepped) it adds a snapshot at once and a `device` event `host_clock_step`
with the size of the step. Wall-stamped sources after the step then map through the new snapshot.

**Video time is the recording clock, and the WebM keeps it.** A frame's `t` is its capture time;
the first frame arrives after `origin_mono_ns`, so a take's first sample is at `video.offset_ns >
0` (0 for a ring save, whose origin is the oldest segment's first sample). ffmpeg shifts a file's
first timestamp to 0, so the WebM's presentation time is **`t - video.offset_ns`**, and the
transcode must make that exact: the muxed segments carry `t` in `tfdt` (as 90 kHz ticks, converted from ns), the command line does not
use `-copyts`, and `webm::check` **asserts the first presentation time is 0 (within 1 ms) and the
last is `span - offset_ns` within one frame interval**, failing the commit otherwise. A still tail
(an Android display sends nothing while the screen doesn't change, so the last sample can be
seconds before the span ends; #1792) is held: when the last sample is more than a frame before
`span - offset_ns`, the transcode clones it once (`tpad=stop_mode=clone:stop=1`) and `setpts` shows
the clone at `span - offset_ns`, in every pass. Everything
that reads video (`recording_frame`, the player, export) adds `offset_ns` once, in `sim_recording::webm`'s
`time_of(t_ns)`; nothing else does the arithmetic. Audio segments are placed in the WebM by the
same offset.

**`audio.offset_ms` is how late the sound is, and nothing is shifted by it** (owner decision, #1057). The
tap's times are exact to 0.1 ms, but an iOS simulator takes about 55 ms from an app playing a sound to the tap hearing it
(54.8 to 55.6 ms over three recordings of tone bursts in Safari, iPhone 17 Pro, iOS 27.2). The manifest of an iOS
recording says so; a player that wants the two closer plays the audio that much earlier. An Android recording has
no such member: it wasn't measured there.

**Why not Perfetto's multi-clock model whole.** Perfetto keeps each source's clock and resolves at
read time through a snapshot graph. Here every source is converted **once, at capture**, and the
source stamp is kept next to it (`src_t`) where one exists. That keeps every reader (the panes, the
player, export) free of conversion code, and the manifest's `clock` is enough to redo a mapping.

**Frame time.** A video frame's `t` is its capture arrival. emu could stamp the guest's present
time in the ring slot header (64 bytes, room after `len`) for an exact value; that is a protocol
change with a version bump and is left until the skew benchmark says arrival stamping is too
coarse (lip-sync tolerance is tens of ms).

## 3. The live encoder

**Reuse `sim-encode`'s loop (`stream::run`, `Pacer`, `PtsClock`) and the host encoder:
VideoToolbox on macOS (`VtEncoder`), OpenH264 on Linux (`openh264` feature).** No new capture or
encode technology.

### One encoder per device: the hub

Today `stream_start` builds its own `Source` and `Encoder` and calls `stream::run` with a sink that
feeds the publisher (`sim-api/src/stream.rs` ~241). A recording must not add a second encode of the
same frames. So the loop moves behind a per-device **encoder hub** (`sim_encode::hub`):

- `Hub::open(device, EncoderConfig)` starts one `stream::run` on its own thread, the first time any
  consumer subscribes, and stops it when the last one leaves.
- A consumer calls `hub.subscribe(Subscriber)` and gets every `AccessUnit` (an `Arc<[u8]>` payload,
  never copied) over a bounded channel. A slow consumer drops from its own queue and asks for a
  keyframe, never blocking the loop (as the WHIP sink already must not).
- The hub's `Controls` are shared. Requests merge:
  - **keyframe interval** is the minimum asked (1 s while a recorder is subscribed, else the
    stream's); a viewer's PLI or FIR still forces an IDR, which only adds a segment boundary to the
    recording. Requests other than a join's are served no sooner than 1 s (`KEYFRAME_GAP`) after
    the last IDR, and one IDR serves every request that waited, the encoder's own included
    (#1814: a ring and two streams had made IDRs of 3 in 4 frames, then two a second);
  - **frame rate and `max_size`**: the encoder's, **set by whoever opened the hub**. A consumer
    that does not ask (omits `fps` and `max_size`) joins and takes them. A consumer that asks for
    different values **gets its own encoder** (`stream_start`'s answer says `shared: false` and
    why), because silently changing a stream's size is worse than the cost of a second encode, and
    the recorder keeps the hub. In particular, **while a ring runs, a `stream_start {max_size: 0}`
    (full size) cannot share**: the ring opened the hub first at the recorder defaults (30 fps,
    `max_size` 1280), and the full-size stream gets a second, full-size encode. A stream with the
    default 1280 shares. The manifest records both `video.max_size` (what was encoded) and
    `video.max_size_requested` (what the recorder asked for, 0 = full), so a reader can tell a
    downscaled recording from a full one; `record_start {video: {max_size}}` on a running hub
    that differs is likewise refused with the size in force;
  - **bitrate**: the WHIP bandwidth estimate retargets the encoder. A recording shares that, so a
    throttled viewer lowers the recording's quality. The hub clamps retargets to a **floor of
    1 Mbit/s** while a recorder is subscribed, and the recording's `video` records the minimum
    seen (`bitrate_min_bps`). A slow viewer then costs the viewer some stalls, not the recording
    its picture. **Several WHIP streams on one device** each report their own bandwidth estimate to
    the hub, which follows the **highest** (above the floor): a stream to a slower server is served
    more bitrate than its estimate says. That is a stated regression against one encoder per
    stream today, and the escape is `stream_start {own_encoder: true}`, which keeps the old
    private encode for a stream whose link must be adapted alone.
- **Pacing and heartbeats are the hub's**, so the idle screen costs one low-rate re-encode as now.
- **Sources** are the existing `IosSource`, `AndroidSource` (the `EMUM` IOSurface path preferred
  with `-gpu metal`; it avoids the ring copy, which is most of Android's 7–10 % today),
  `LinuxSource`. The recorder works on every device the stream does.

### Segments

- **GOP 1 s** (`keyframe_interval` 1 s), every IDR carrying SPS/PPS (already so). Seek decodes at
  most one second of frames from the IDR, which a hardware decoder clears in a fraction of a frame
  time *(unmeasured: seek latency is a benchmark row)*. The research estimated +10–15 % bytes for
  1 s over 2 s IDRs *(inferred)*; the benchmark checks it.
- **Segment 2 s** (two GOPs), cut at an IDR. It bounds file count (30 for a 60 s ring, 1800 an hour
  for a long take), keeps the per-segment `moof` overhead low, and bounds what a crash can lose
  (the open segment, at most 2 s). Segment length is a constant in `sim_recording::recording`, not a
  parameter.
- **Container: fragmented MP4 (`init.mp4` + `.m4s`)**, written by a small pure muxer in
  `sim-core` (`fmp4.rs`: `ftyp`, `moov` with its video track, `mvex` and `avcC`, `moof` with `traf` and `tfdt`, the sample run box, `mdat`)
  with tests that parse its own boxes. Annex B in, length-prefixed samples out (`annexb.rs` has the
  scan). fMP4 over MPEG-TS or raw Annex B because a segment is independently decodable with the init
  segment, the ring keeps whole segments as plain byte buffers, and a crash leaves every sealed
  segment readable ([ffmpeg-formats](https://ffmpeg.org/ffmpeg-formats.html)). It is a *transient*
  container: the transcode replaces it.
- **Timestamps**: the sample's `pts` is its capture time on the recording clock at a 90 kHz
  timescale; `tfdt` is the segment's first sample, **in 90 kHz ticks** (the file's unit). Every other time in the
  design and the manifest, `tfdt_base_ns` included, is nanoseconds; the one conversion is
  `ns = ticks * 1_000_000_000 / 90_000`, in `fmp4.rs`'s `ticks_to_ns` / `ns_to_ticks`. Variable frame rate stays variable (heartbeats
  keep the gaps honest).
- **No B-frames** (the encoder is real-time, `ProfileLevel` baseline/main as configured), so decode
  order is presentation order and a frame at time `t` is the last sample at or before `t`.

## 4. The always-on ring

`record_ring {device, seconds: 60}` (and the desktop's per-device setting) subscribes a **ring** to
the hub; `record_save {device}` turns the last `seconds` into a recording. The ring is a Set
method of its own, not a mode of `record_start`: arming is idempotent (`seconds: 0` disarms),
it has no lease and no id, and its only output is a later `record_save`. It is a recorder with the
disk sink swapped for memory, so it shares the code the explicit recorder runs.

**In memory, not on disk.** Reasons, in order:

1. **Write volume.** At the measured 2.5–4.2 Mbit/s while the screen moves, a disk ring writes
   0.3–0.5 MB/s per device, 27–45 GB a day per device if always on *(arithmetic)*. That is real SSD
   wear on a machine that should be running a farm, for data that is almost always discarded.
2. **Bounded size.** 60 s at 4 Mbit/s is 30 MB per device *(arithmetic)*, and an idle screen is far
   smaller. A byte cap makes that a hard limit.
3. **A ring that survives a crash is not needed.** The case it serves is "something just went
   wrong, keep it": the process is alive to be asked. An explicit recording writes to disk from the
   first segment and does survive a crash.

What the ring holds, per device, all in one `Ring` (pure logic in `sim-core`, tested on a fake
clock): a deque of sealed video segments (`Arc<[u8]>`, 2 s each) and the open one; the init
segment; the events, log lines, flows and perf samples of the same window (each its own deque
trimmed by time); audio PCM segments when audio is on. It evicts whole segments from the front when
the window exceeds the ring's seconds plus one segment, or the bytes exceed the **budget** (default
48 MiB per device, video plus tracks; `record_ring {bytes}` overrides). It never evicts the segment holding the
oldest retained IDR's start, so the window always begins at a keyframe.

**One sink for disk and ring.** A take and a ring write the same lines. `sim_recording::recording::TrackSink`
(`append(line)`, `flush()`, `mark(t)`) has two implementations: `DiskSink` (the `TrackWriter` with its
`.idx`) and `RingSink` (a time-trimmed deque). Taps (events, logs, flows, samples) are written
against the trait once, and a ring save replays a `RingSink`'s deque into `DiskSink`s.

**What save does** (`record_save {device, seconds?}` → `{id}`; the ring's own save, since a take is
already on disk): under the ring's lock, clone the
segment `Arc`s and the track slices (cheap: no byte copy), release the lock, and write them to a
new recording directory with the clock origin at the oldest retained segment's start. Capture goes
on while it writes. **Time base:** the retained segments' `tfdt` are on the hub's epoch (the ring's
own origin, long before the saved clip), while the new recording's origin is the oldest retained
segment's start. Patching `tfdt` would copy every segment, so the manifest records
`video.tfdt_base_ns` (the epoch's offset from the new origin) and a reader of H.264 segments maps a
sample's time as `ticks_to_ns(tfdt) - tfdt_base_ns` (nanoseconds). `video/index.jsonl` is written at save in the new origin's time, and the
event, log, flow and sample rows are rebased as they are written. Takes have `tfdt_base_ns: 0`. The transcode applies the same offset (`-itsoffset`
equivalent) so the WebM still starts at 0. It then writes the manifest (`origin.kind: "ring_save"`, `video.state:
"segments"`) and queues the transcode ([section 5](#5-transcode)). A save is therefore cheap in
the hot path: no encode, no copy of video bytes beyond the write.

**Triggers.** The first release saves on `record_save` and the desktop's save button. Saving on a crash seen in logs or on a `perf_check` breach (which already writes
a `budget_breach` record; it would gain a clip) is a later issue behind the same method.

**Budget.**

| Resource | Target | Why |
| --- | --- | --- |
| CPU per recorded device | no more than the stream's measured cost: iOS 2.7–4.2 % of a core plus 0.9–1.5 % in `VTEncoderXPCService`; Android 6.9–9.8 % (3 % less with the IOSurface path) *(`docs/streaming.md` "Encode cost", M3 Max, 2026-11-27)* | the ring *is* the stream's encode; the hub adds a deque push and a segment mux |
| Memory per device | 48 MiB hard cap; 30 MB typical while moving | measured, not assumed, in the benchmark below |
| Disk | none while only the ring runs | memory ring |
| Frame pacing of the device | no change in `frames` p95 interval or long frames, ring on vs off | the encoder must not steal the display path |
| Farm density | `farm_ceiling` devices booted and settled, with the ring on for all, equals ceiling with it off | density is what the farm sells |
| VideoToolbox sessions | a per-host ceiling measured, with a fallback to no ring beyond it | hardware sessions are finite *(unmeasured)* |
| **Always-on log tap** | one `adb logcat -v threadtime,monotonic,usec` per Android device and one `log stream --style ndjson` per iOS device, parsed and trimmed to the ring's window; CPU and process count measured per device, idle and under a log storm. A ring may run without logs (`record_ring {logs: false}`); the default is whatever the benchmark supports | the only always-on *host processes* the ring adds: a farm of N devices gets N of each |
| **Capture proxy** | the ring never turns HTTPS inspection or shaping on. It records flows only if a proxy already runs (paying the proxy's own cost), and the socket-row poll it uses without one is measured | inspection decrypts; a ring must not change what the device trusts |
| **Linux (OpenH264) software encoding** | the encode runs on the CPU for every ringed device (`docs/streaming.md` "Encode cost on Linux" has the measured per-device cost); N devices ringing cost N encodes. **The Linux ring is not a candidate for default-on** unless the density benchmark on Linux says otherwise, and `record_ring` there answers with the measured per-device cost in its `note` | on macOS the encoder is a hardware block; on Linux it is the cores that run the guests |

The ring's memory counts in **admission** (`dd10ade`: emu's guest RAM is counted once per emu), as
the ring's byte budget per device, so `admission_check` and `farm_status` see it.

### Measure before the ring is on by default

The ring stays **default off** (no ring armed: `record_ring` is never called). Turning it on by default needs the rows below in
[`docs/benchmarks.md`](../benchmarks.md), each from `scripts/bench/` under the quiet-host protocol
(`quiet.sh`, a host record, `summarize.py check`), ring on and off, same host, same day, median of
three or more:

1. **Frame pacing:** `frames` p95 interval and long frames during `scripts/android-jank.sh`'s
   launcher swipes, and the iOS equivalent.
2. **CPU per device:** host CPU of the device's emu (or simulator) plus encoder processes, idle and
   swiping, full size and `max_size` 1280.
3. **Density:** devices booted and settled under `farm_ceiling` N with the ring on for all, against
   off (`scripts/bench/` farm script; `docs/farm.md`).
4. **Settle time** of a device recording from boot.
5. **Bytes** per minute idle and active, per track; resident memory of the ring.
6. **Encoder sessions:** how many concurrent VideoToolbox sessions the host takes before frame
   pacing moves.
7. **Seek latency** (player): click to frame shown, p50 and p95, at 1 s and 2 s GOPs, on H.264
   segments and on WebM.
8. **Skew:** a scripted tap on a screen that flashes where it is touched; event `t` against the
   first changed frame.
9. **Always-on taps:** host CPU and process count of the ring's `adb logcat` / `log stream` per
   device, idle and under a log storm; on Linux the OpenH264 cost per ringed device and the
   density with N ringed devices.
10. **Ownership:** the cost of a call forwarded to `owner.sock` (p50/p95), and the extra encode
    when a stream runs in another process from the recorder.
11. **Transcode:** wall time, CPU and output size per minute of recording, and frame pacing of live
   devices while it runs.

The decision to flip the default is the owner's, on those rows; until then `record_ring` is an explicit
opt-in per device.

## 5. Transcode

On `record_stop` and on `record_save`, the recording is a directory of H.264 segments that already
plays. A **transcode worker** (one job at a time per host, enforced by a lock file, see [Ownership](#one-transcode-queue-per-host)) turns `video/` (+ `audio/`)
into `video.webm` and removes them.

**Tool: the host's `ffmpeg`, as a subprocess.** The alternatives:

| Option | Verdict |
| --- | --- |
| libvpx linked into simee (`vpx` FFI crate) | Needs a C build and a new `unsafe` crate in AGENTS.md's allowlist (an owner call), for an encoder that is only used offline. Process isolation, cancel by kill and `nice` all come free with a subprocess. Not chosen. |
| the host's own `ffmpeg` (`SIMEE_FFMPEG`, else `PATH`; `sim_core::ffmpeg`) | **Chosen** (owner decision, 2026-11-30). One tool does the H.264 demux, the VP9 and Opus encode and the WebM mux, and progress is machine-readable (`-progress pipe:1`). simee neither ships nor downloads one. |
| `ffmpeg` pinned and provisioned by `emu-sdk` (verified download, like `tracing.rs`) | Built and dropped: hosting and license-checking a build per host is a burden the user's own install avoids (#1047, #1076). Not chosen. |
| Browser MediaRecorder or WebCodecs in the desktop | No VP9 two-pass; a headless host (CLI, MCP, a farm) has no window. Not chosen. |

**Finding it.** An explicit path (`SIMEE_FFMPEG`) wins and is the only one tried; else the first
`ffmpeg` on `PATH` by `sim_core::exe`'s rules (`ffmpeg.exe` on Windows), then in the folders package managers
install it in, since cron and launchd give a short `PATH`. One that is there and can't be run, or doesn't answer, is
`Unanswered` and not `Missing`: the queue waits for it (#6298). It is probed (each command bounded to 10 s, so a hung ffmpeg can't hang the API)
and the answer cached per path until the file's modification time or size changes (an in-place upgrade is seen): the version from `-version` and, from `-hide_banner -encoders`, whether
`libvpx-vp9` and an Opus encoder (`libopus`, else `opus`) exist. ffmpeg's own `opus` encoder is
experimental: the transcode passes `-strict experimental` with it (`Report::audio_args`) and the inventory item notes it. `tooling_inventory`'s `kind:
"ffmpeg"` item reports found or missing, the path, the version and those encoders.

**Options, not just encoders** (#1617). An ffmpeg can have both encoders and still not know an
option the transcode sets: ffmpeg 4.4 (Ubuntu 22.04's) has no `-fps_mode`, added in 5.1, and
answers it with "Option not found". So the probe also reads `-hide_banner -h full` and keeps which
frame-time option the build has, `-fps_mode`, else the older `-vsync` (the same `vfr` setting,
which the transcode then passes), and checks that `libvpx-vp9` lists every option the transcode
sets (`-crf -deadline -cpu-used -row-mt -tune-content -auto-alt-ref`) and `libopus` its `-vbr
-application`. It reads the options rather than the version, since a git build's version (`N-…`)
says nothing. A build missing one is refused up front like one missing an encoder: its version,
the options, and the install hint, with the recording kept as H.264.

**Optional.** Nothing in recording needs ffmpeg: segments are H.264 and play as they are
(`video.state: "segments"`, `transcode_off`). Only the transcode and save steps need it, and when it
is missing or lacks an encoder or option they say so with the host's install command (`brew install ffmpeg`,
`apt install ffmpeg`, `winget install ffmpeg`) and leave the recording as playable H.264, a correct if
larger recording.

**License.** simee doesn't distribute ffmpeg, so whichever build the user installed is their choice
and simee doesn't check its license (owner decision, 2026-11-30: no LGPL enforcement).

**Settings** (`transcode.preset`, default `size`):

| Preset | Command shape | Use |
| --- | --- | --- |
| `size` (default) | `-c:v libvpx-vp9 -b:v 0 -crf 36 -pass 1/2 -deadline good -cpu-used 2 -row-mt 1 -tune-content screen -g 60 -auto-alt-ref 0 -fps_mode vfr -enc_time_base:v 1/1000` (`-vsync vfr` before ffmpeg 5.1); audio `-c:a libopus -b:a 48k -vbr on -application audio` | what the owner asked: the smallest file that scrubs. Two-pass constant-quality, screen-content tuning (a device screen is mostly flat), a 2 s keyframe so the WebM's Cues give a seek within 2 s of decode |
| `fast` | single pass, `-cpu-used 5 -crf 38` | a farm that cannot spare the CPU; larger file |

`-crf` and the keyframe interval are the first things the size benchmark tunes; the values above
are starting points *(unmeasured)*. The video keeps its variable frame rate, on a millisecond encoder time base: ffmpeg's default is one over the input's average frame rate, a few frames a second for a mostly still iOS take, and that grid moved frames, the held last frame too, by up to hundreds of milliseconds (#1875). The WebM's timestamps are the recording clock **minus
`video.offset_ns`** (section 2, "Video time"): a `t` from the track files is the WebM presentation
time plus that one offset, applied in `sim_recording::webm::time_of` and nowhere else.

**Low priority.** The worker starts ffmpeg with `nice -n 19` and, on macOS, under `taskpolicy -b`
(background QoS: low CPU, I/O and timer priority); on Linux `ionice -c3` when present. It runs one
job at a time per host. Admission treats a running transcode as host load: while a boot or a
settle is in progress the worker waits (`admission_check`'s host-load signal), so a farm booting
devices is not slowed by a transcode. The benchmark above measures the pacing of live devices
during a transcode.

**Atomic and recoverable.** ffmpeg writes `video.webm.part`; on exit 0 the file is checked (a
`ffprobe`-free check: EBML header and Cues parse in `sim_recording::webm`, first presentation time 0 within 1 ms and last `span - video.offset_ns` within one frame interval, the
same check as section 2), renamed to `video.webm`, the manifest updated (`video.state: "webm"`), and only then are
`video/` and `audio/` removed. On failure the segments stay and `warnings` gets
`transcode_failed:<reason>`. ffmpeg runs in its own process group, so a Ctrl-C at the terminal
doesn't reach it. When simee shuts down (SIGINT or SIGTERM) it kills ffmpeg's whole group and puts the
recording back to `segments`, with a `transcode_interrupted:<reason>` warning, for the next worker; the fifth
interruption fails it. An ffmpeg that a signal ended on its own (a segfault, the out-of-memory killer) is
a crash: `failed` with `transcode_failed:ffmpeg_signal_<n>`. A worker that finds an ffmpeg its killed
predecessor left behind (`video.tmp/ffmpeg.pgid`) stops its group first. A process with no ffmpeg takes
the host lock before marking the queue `transcode_off`, so it never marks what another process is encoding. With no usable ffmpeg the queue is marked `transcode_off` with
`transcode_off:<install hint>` in `warnings`, and no longer counts toward the backlog. The WebM and its
directory entry are fsynced before the manifest says `webm`, and `video/` goes only after that. The queue is the set of recordings whose `video.state` is `segments` or `transcoding`, and every
long-lived front end scans for them at startup ([Ownership](#one-transcode-queue-per-host)). `record_stop` and `record_save` return as soon as the manifest is written with
`video.state: "segments"`; **they do not wait for the transcode**. `record_status` / `recording`
report its state and progress.

**Ring saves** transcode the same way; the saved segments are not lost if the host never gets to
it.

## 6. The API

Rule from AGENTS.md: each capability is a `sim-api` method (`METHODS`, `methods.rs`, `catalog.rs`),
then a CLI subcommand, and an MCP tool with no code in `sim-mcp`. New parameter names are typed in
`schema.rs`; `docs/api.md` and `docs/mcp.md` get their rows in the same change as the method.

| Method | Platforms | Parameters | Answer | Effect |
| --- | --- | --- | --- | --- |
| `record_start` | Android, iOS | `device`, `video?` {`fps`, `max_size`, `bitrate`}, `audio?`, `logs?` (true), `network?` {`bodies?`}, `perf?` (true), `lease_s?`, `keep?` | `{id, lease_token, state, shared_encoder, owner}` | `Act` (writes under the state dir; starts the encoder; becomes the device's owner or asks it) |
| `record_ring` | same | `device`, `seconds?` (5–600; 0 disarms; omitted reads), `bytes?`, `logs?` | `{armed, seconds, bytes, fill, owner, note?}` | `Set` (arming twice changes nothing) |
| `record_stop` | same | `id` (a take) | the manifest | `Set` (stopping a stopped recording changes nothing) |
| `record_save` | same | `device` (its ring), `seconds?`, `label?`, `keep?` | `{id}` | `Act` |
| `record_mark` | same | `id` or `device`, `label` | `{t_ns}` | `Act` (`device` marks every take and the ring on it, so a marker is in any clip saved later) |
| `record_status` | same | `id` or `device` (answers `{ring, takes: [...]}` together) | state, `t_ns`, bytes per track, ring fill, encoder sharing, transcode progress; renews the lease only with `id` and `lease_token` | `Read` |
| `recordings` | same | `device?`, `limit?`, `cursor?` | a page of manifests' summaries | `Read` |
| `recording` | same | `id`, `keep?`, `label?`, `reveal?` | the manifest, redacted unless `reveal` | `Read`; `Set` when `keep` or `label` is given; `Danger` with `reveal` |
| `recording_events` | same | `id`, `track` (`events\|logs\|network\|perf\|signposts\|client`), `source?`, `from_ns?`, `to_ns?`, `q?`, `limit?`, `cursor?`, `reveal?` | rows in time order with `next_cursor` | `Read`; `Danger` with `reveal` |
| `recording_frame` | same | `id`, `t_ns`, `max_size?`, `path?` | the screen at that time as `screenshot` returns it (path, else base64 `png`; MCP withholds `path` and returns an image block, as for `screenshot`), with `t_ns` of the frame actually shown | `Read` |
| `recording_attach` | same | `id`, `record_id?` or `path?`, `kind`, `t0_ns?`, `t1_ns?`, `name?` | what it attached, and how many there are | `Set` |
| `recording_export` | same | `id`, `format` (`bundle\|webm\|mp4\|perfetto\|har\|automobile_plan`), `path`, `range?`, `redact?` (true), `reveal?`, `touches?` | `{path, bytes, redacted, warnings}` | `Danger` (writes a host path, like `export`); with `reveal`, as `network_har` |
| `recording_delete` | same | `id` | `{deleted}` | `Destroy` |

- **Leases.** `record_start` takes a lease like `stream_start` (default 120 s) and answers with a
  `lease_token`; **only `record_status {id, lease_token}` renews it** (`record_status {device}` and any
  call without the token read and never renew; see Ownership), so a client that crashed does not record
  forever and a poller cannot keep a take alive. A recording with `lease_s: 0`
  (the desktop's button) has no lease and ends on `record_stop` or the process's exit. The CLI's
  foreground `simee record start` takes a 30 s lease and renews it every 10 s, so when another
  process owns the device and the take runs there, a killed CLI leaves it for 30 s at most. A ring has no lease; it runs until `record_ring {seconds: 0}` or its owner exits.
- **What `device` addresses.** A device can have a ring and any number of takes at once. Takes are
  addressed by **`id`** (`record_stop`, `record_status {id}`); the ring by **`device`**
  (`record_ring`, `record_save`); `record_status {device}` and `record_mark {device}` cover both.
  `record_stop {device}` is an error that names the take ids.
- **Where the clock starts.** `record_start` returns after the first frame is encoded (so the
  manifest's `video` is real) and `clock` is written. `record_mark`'s `t_ns` is on the recording
  clock.
- **Attachments.** `recording_attach` takes a file or an existing perf-store record
  (`perf_records`), and its time range. Records the perf store makes **while a recording is
  running** on the device (a `perf_record_open` of a Perfetto or xctrace capture, `ui_updates`,
  `mem_heap`, a `budget_breach`) attach automatically with their `t0`/`t1` mapped by the clock
  rules; the hook is in `perf/record.rs`' commit.
- **Frame at time.** `recording_frame` finds the video's covering segment (the `index.jsonl`, or
  the WebM's Cues), decodes from the preceding IDR and returns the last frame at or before `t_ns`.
  For agents and the CLI it is a one-shot decode (the host's ffmpeg:
  `-ss <t> -i video.webm -frames:v 1`; `sim_encode`'s `Decoder` for H.264 segments). The desktop's
  player does not call it per frame: it holds a persistent decoder ([section 7](#7-the-desktop)).
- **Paging.** `recordings` and `recording_events` use the existing `limit` / `cursor` paging
  (`catalog::paged`, at most `MAX_LIMIT`). The cursor is `(t_ns, line)` so a pane can page both ways
  from the playhead.
- **Which are MCP tasks (`tools::LONG_RUNNING`).** Only `recording_export`: it can transcode or
  copy a long recording for tens of seconds. `record_start` and `record_ring` return at once; `record_stop` and
  `record_save` return before the transcode (above), so they are not tasks; `recording_frame` is a
  bounded one-shot decode.
- **MCP toolset.** A new `Group::Record` in `catalog.rs`, named `record`, serving all of these.
  **Not in `core`** (`catalog::CORE` and `tools-list-core.json` are unchanged, which the existing
  snapshot test pins), so the default `tools/list` does not grow. A client adds it with
  `SIMEE_MCP_TOOLSETS=core,record`. `docs/mcp.md`'s toolset and tool tables gain the rows (a test
  fails otherwise), and an MCP prompt ("capture a bug": start a ring or a recording, reproduce,
  `record_save`, read `recording_events`) names the tools and the toolset. Policy: `record_start`,
  `record_save` and `recording_export` ask for confirmation under the same rule as other `Act` and
  `Danger` tools; `recording {reveal}`, `recording_events {reveal}` and `recording_export {reveal}` confirm like
  `network_flows {reveal}` and `network_har {reveal}` (`docs/mcp-safety.md`).
- **`schema.rs` types** (each new name, so the missing-name test passes): `id` (string, the
  recording id; check it does not collide with an existing `id`), `seconds` (integer, 5–600; check it against existing uses),
  `bytes` (integer), `keep` (boolean), `own_encoder` (boolean), `track` (enum), `source` (string), `from_ns`, `to_ns`, `t_ns` (integer),
  `t0_ns`, `t1_ns`, `range` (object `{from_ns, to_ns}`), `label` (string),
  `format` (enum, shared name: check against `export`), `redact`, `reveal` (existing),
  `kind` (enum), `record_id` (string), `bodies` (existing), `audio`, `logs`, `perf`, `network`
  (booleans or objects, as typed).
- **CLI** (`apps/simee`): `simee record start|stop|save|mark|status`, `simee recordings`,
  `simee recording show|events|frame|attach|export|rm`; each a thin call. `simee record start`
  with no `--detach` records in the foreground until Ctrl-C, then stops (and prints the id).
- **Surface for the desktop and sockets.** The desktop uses the same methods through its API
  worker (`debug.rs`) except the per-frame decode.

## 7. The desktop

### The record button and the indicator

The canvas holds the device alone today (`view.rs`: picker, screen and controls, sidebar), with the
framerate HUD overlaid in its top-left corner (`hud.rs`). The record control is the same kind of
overlay:

- **Button**: bottom of the stage, centered under the screen: a circle (record), becoming a rounded
  square with elapsed time while recording; click toggles `record_start` / `record_stop`. Shift-
  click starts with audio (iOS and Android). Keyboard: ⌘⌥R. It is on **every platform and form factor** that has a
  display (the same rule the toolbar follows in `controls.rs`), and in pop-outs.
- **Ring indicator**: when a ring is armed for the device, a small steady dot beside the button (the
  mark's activity colors; `mark.rs`), with a tooltip "Last 60 s buffered, click to save". A **save**
  affordance on the dot calls `record_save`; the toast says where the recording is.
- Both read `record_status` through the existing once-a-second feed the HUD uses (`hud.rs`'s
  `Feed`), nothing new polls while neither is on.
- **Settings** (`settings.rs`): per-device "Keep the last 60 s" toggle, off by default, with the
  measured cost beside it once the benchmarks exist (never a number before).
- **Direct input** the desktop sends without the API (iOS `Hid` calls in `ios.rs`, Android's
  `display.sock` lines in `android.rs`, keys in `keys.rs`) is reported to the recorder by the
  desktop, in the same call that sends it (`sim_api::record::note_input`, which hands it to the device's owner: in process when the desktop owns the take, else over `owner.sock`); the API methods are
  recorded by the dispatcher hook. A tap is one `input` event whichever path made it.

### The player

Opening a recording (from the Recordings pane, a palette entry or a double-click) puts the device
canvas into **playback mode**:

- **Screen**: the decoded frame at the playhead, in the same surface the live device uses
  (`surface.rs` zero-copy on macOS; a CPU upload elsewhere). The device's bezel and rotation at that
  time come from the recorded rotation/fold events. Live controls are disabled and labeled.
- **Decode**: a persistent decoder thread. macOS: VideoToolbox through `sim-coresim`'s existing
  boundary. VP9 for the WebM; H.264 (`Decoder`) for segments not yet transcoded. Whether VideoToolbox
  decodes VP9 on the target Macs (`VTIsHardwareDecodeSupported(kCMVideoCodecType_VP9)` and its
  software path) is the first thing the decoder issue checks; its fallback is a persistent ffmpeg
  decode pipe (the same host tool), and a libvpx FFI crate only with the owner's approval of
  a new `unsafe` crate. Linux: the ffmpeg pipe. The spike ([#1063](https://github.com/auto-mobile-oss/simee/issues/1063)) judges each decode path by its p95 click-to-frame at 1280 px: 100 ms or less passes, up to 250 ms passes with the nearest-earlier-frame rule, above that fails (one-shot `recording_frame`: 1 s). The decoder keeps the decoded GOP, so scrubbing
  within it is a copy, and steps forward decode only the next frame.
- **Transport**: play/pause (space), speed 0.25×–4×, step frame (←/→), step event (⇧←/⇧→, the
  previous/next row of the focused track), jump to marker (M / ⇧M), loop a range. All driven by the
  shared cursor below.
- **Built so far** (#1054's first slice, `desktop/src/player.rs` over `sim_recording::playback`): the
  session per open recording, the transport (the keys above, plus `[` / `]` for the speed ladder
  0.25, 0.5, 1, 1.5, 2, 4×, I / O for the range's start and end, L to loop it (the whole recording when
  none is selected), Home / End, Esc back to the live device) and a scrubber; the frame index read
  from the segments or the WebM; the decoder thread with the GOP cache; the stage switching to
  playback. Until the timeline (#1066) says which lane has the focus, ⇧←/⇧→ step through the events
  track's input, device and app rows as one list.
- **The persistent decoder** (#1054's second slice, `sim_api::RecordingDecoder`, `crates/sim-api-record/src/decoder.rs`):
  the thread's source keeps one decoder open for the whole session and feeds it the recording's
  frames one at a time: a segment's H.264 samples as Annex B (the SPS and PPS before a keyframe),
  the WebM's VP9 blocks as they are (`sim_recording::webm::video_blocks`). A step forward feeds one
  frame; a seek into another GOP feeds from its keyframe; a failure makes the next call start at
  the keyframe. The decoder is the host's ffmpeg kept running, reading IVF on stdin
  (`sim_core::ivf`) and writing RGBA: IVF frames each unit, so ffmpeg decodes it as it arrives,
  where a raw Annex B stream waits for the next frame's start code (one frame behind, measured).
  The input's probing options (`-probesize 32 -analyzeduration 0 -fpsprobesize 0`) stop ffmpeg
  holding the first frames back, and `-threads 1` on the output stops the frame-threaded rawvideo
  encoder (ffmpeg 7) holding each picture until the next. A Linux build with `openh264` decodes
  H.264 in process instead. VideoToolbox's decoder reports sizes, not pixels, so macOS decodes
  through ffmpeg too for now. A WebM the decoder can't read (a codec IVF can't carry) falls back to
  `recording_frame` per frame. The surface handoff and the bezel and rotation from recorded events
  are still to come.
- **Timeline**: one lane per track under the screen, in this order: video filmstrip (hover shows
  `recording_frame`; a 1 fps strip is generated on demand and cached in memory, not stored);
  input (taps as dots, swipes as ranges); device events; app lifecycle and crashes; network (flows
  as ranges, colored by status); logs (density, errors as ticks); perf (`frames.fps`, long frames,
  `cpu.pct`, `mem.footprint` as sparklines); attachments (ranges; double-click opens the file with
  `perf_record_open`); markers. Dragging selects a range; click or drag on any lane moves the
  cursor; the wheel zooms.
  **Built** (#1066, `desktop/src/timeline.rs` over `sim_recording::timeline::list`): under the
  transport, the session holding it beside its cursor. A drag on a lane selects a range and a drag
  on the ruler moves the cursor (a click anywhere moves it); the wheel zooms about the pointer and
  pans sideways. The filmstrip is a placeholder band until the player makes thumbnails. The lanes
  are drawn per pixel column, so their cost is the width's, not the row count's.

### Touch indicators (#3006)

A recording's taps, long presses and swipes are drawn over the frame at their recorded times: a
ring that grows and fades for a tap, one held at full size for a long press (a `tap` with
`hold_ms` of 500 or more), a ring and a fading trail for a swipe. `sim_recording::recording::touch`
is the pure model (the same time gives the same marks); the player lays them over the frame as a
vector layer on the host (the desktop's own clicks and drags, recorded as raw `touch` samples, draw as taps and trails too), so the recording and the device never change and the same take renders
with or without them. `PlaybackSession::touches` holds the `Style` (`size` as a fraction of the
frame's width, `color`, `fade_ms`) or `None` for none. Not yet: a take script's step that sets the
style, and the scene's screen reading it (the scene has no recording source yet).

A touch's coordinates are the screen's pixels, and the video is usually smaller, so the manifest's
`device.screen` (or `device.displays`) is what places it: `touch::Screens::place`. A scaled recording
made before simee noted `device.screen` (#6420) says nothing of its screen's size, and its touches
aren't drawn.

`recording_export {touches}` (#6420) draws the same strokes into an `mp4` or a `webm`. The host's
ffmpeg decodes, composes and encodes; simee sends it transparent frames with the marks on them, 60 a
second while there is a mark and none while there isn't, each with its own time (raw RGBA in Matroska).
The recording's frames keep their times and their colors: ffmpeg's `streamselect` repeats the frame that
stands at each of the marks' times, and `overlay` draws on it. The cost is an encode, so the copy
without `touches` stays the default. `screenrecord`'s recordings (the stock path) fit a turned screen
into the size they began with, and a touch after the turn is drawn where it would be without it.

### One shared cursor

The pure model lives in `sim_recording::timeline` (tested without a window): a `Cursor { t_ns, anchor: Option<(Track, line)>,
playing, speed, range }`, the track registry, and the queries every pane needs: `row_at(track, t)`
(the last row at or before `t`), `t_of(track, row)`, `window(track, t, n)` (rows around the playhead).
There is **one `Cursor` per open recording** (a `PlaybackSession` keyed by recording id in `main.rs`'
state), not one per app: two recordings open side by side move independently, and a pop-out of the
same recording shares its session. Nothing else stores a time.

Rows can share a `t` (a burst of log lines in one millisecond, a tap's down and up), so the cursor
also carries an **anchor** `(track, line)`: the row the user selected. A seek from a row sets both
`t_ns` and the anchor; a seek from the timeline or playback clears it. A pane highlights the anchored
row when its `t` equals the cursor's, else `row_at(t)`, so the third of five rows at one `t` stays
selected as the other panes follow.

- **Playback scrolls the panes.** Each frame the player advances the cursor; the **Logs**, **Network**
  and **Events** panes, when open, scroll to keep the row at the cursor in view and highlight it,
  unless the user scrolled them by hand (then a "Follow" chip appears; clicking it re-attaches).
- **Selecting a row seeks.** Click a log line, a request row or an event row: `seek(t_of(row))`.
  The screen decodes the frame at that time, the other panes scroll to match, the timeline
  moves. Arrow keys within a pane step rows and seek.
- **Panes in recording mode** read `recording_events` pages instead of the live streams
  (`debug.rs`'s log read, `requests.rs`' stream). They keep their own columns, filters and detail
  views; only the row source and the cursor differ. Filters apply in the query (`q`, `source`), so
  a filtered pane's rows still seek.
- **Events pane** is new: one row per `input`, `device`, `app` and `marker` event (type, args
  summary, duration), the track nothing in the live desktop shows today, in `PaneId` and
  `registry.rs`. In live mode it shows the recorder's own events as they happen when a recording or
  ring is on, and is otherwise empty with a line saying how to start one.
- **Built** (#1056, `desktop/src/events.rs`): the Events pane and the Logs and Network panes in
  playback, each a list of the session's rows read with `recording_events` (searches as `q`),
  lighting the cursor's row (`Cursor::highlighted_among` for the Events pane's several tracks),
  seeking and anchoring on a click, stepping on ↑/↓, and following until the wheel detaches it (a
  Follow chip re-attaches). The live Events pane (the recorder's own events as they happen) and a
  pop-out sharing the session are still to come.
- **A frame the decoder has not caught up with** shows the nearest earlier decoded frame and the
  requested time; the cursor is the truth, the picture follows.

### Desktop files touched

| File | Change |
| --- | --- |
| `desktop/src/record.rs` (new) | record button, elapsed time, ring indicator, save; state from `record_status`; actions |
| `desktop/src/player.rs` (new) | playback mode: transport, decoder thread, frame handoff to the surface |
| `desktop/src/timeline.rs` (new) | the track lanes, hover, range select, zoom, markers; draws from `sim_recording::timeline` |
| `desktop/src/recordings.rs` (new) | the Recordings pane: list, open (emits `Action::OpenRecording`; until the player exists it only selects), keep, rename (`recording {id, label}`) and delete (asks first); its calls go through the debug panel's API worker and name no device. Export and attach follow |
| `desktop/src/events.rs` (new) | the Events pane, live and recorded |
| `desktop/src/main.rs` | one `PlaybackSession` (with its `Cursor`) per open recording, recording-mode state, actions, poll, tests (headless `--snap` scenes `record`, `playback`) |
| `desktop/src/view.rs`, `hud.rs` | the overlay slot and the record control beside the framerate HUD |
| `desktop/src/sidebar.rs`, `registry.rs` | `PaneId::Recordings`, `PaneId::Events`; their sections and tools as data |
| `desktop/src/debug.rs`, `requests.rs` | Logs and Network panes read recorded rows and follow or move the cursor |
| `desktop/src/ios.rs`, `android.rs`, `keys.rs` | report direct input to the recorder |
| `desktop/src/palette.rs`, `icons.rs` | palette entries (record, save last 60 s, open recording); record/stop/ring icons |
| `desktop/src/settings.rs` | the per-device ring toggle |
| `desktop/src/surface.rs` | accepts a decoded frame (no new `unsafe`: it is given an IOSurface it already knows) |

`desktop/` is its own workspace; its tests run with `cd desktop && cargo test`, and a Linux host
renders through lavapipe, so the headless scenes are the evidence (dark and light, per the design
audit rule).

## 8. Redaction

**Raw locally, redacted on anything that leaves the host.** A recording on disk is raw so engineering
playback is faithful; `recording_export`, the MCP's `recording_events` and any later publish
redact by default (`redact: true`), and `reveal` is the explicit, confirmed opposite. The manifest's
`redaction.state` says what a file is: `raw` (as recorded) or `redacted`; an export is a
*new* directory or bundle, never an in-place edit.

Use the **existing rules**, in one place. They are in `sim-mcp/src/audit.rs` today (`SECRET_KEYS`,
`SECRET_WORDS`, `redact`, `redact_text`); `sim-api` cannot depend on `sim-mcp`, so the redactor
**moves to `sim_core::redact`** (pure, tested), and `audit.rs` re-exports it, with its tests intact.
Then:

| Track | On export |
| --- | --- |
| Events | `args` through `redact(tool, args)` (secret keys masked; content arguments such as `type`'s text, an `sms` body, a notification's text and a `console` command (the list is `sim_core::redact::content_fields`; a plan run record uses it too) become `[redacted (N bytes)]`, as the audit log writes them). `key` events keep their time and `type`, and their key name is masked: a key sequence is typed text |
| Logs | each `msg` through `redact_text` (`password=`, `token:`, `Bearer ...`); lines that match nothing are untouched |
| Network | the HAR rules (`sim-netshape/har.rs`): credential headers and secret query values `[redacted]`; bodies dropped (sizes kept) unless the export asks for `bodies`; `bodies` or `reveal` are `Danger` as `network_har` is |
| Perf | none: numbers |
| Attachments | a Perfetto or xctrace file can hold command lines, paths and strings. Exported only with `reveal`; otherwise omitted, and the bundle's manifest lists what was left out, with why |
| Video and audio | **not redacted**. Pixels cannot be masked after the fact without knowing where the secrets are. An export sets `warnings: ["video_unredacted"]`, and the export's answer says so. Masking rectangles (drawn by the user, or taken from secure text fields in the accessibility tree) are a follow-up; they apply in the transcode's filter graph and are out of this epic's scope |

The export also writes `redaction: {state: "redacted", rules: <version>}` and the list of tracks
touched. `rules` is a version number in `sim_core::redact`, so a later change to the rules is
visible on old exports. A redaction test per track feeds a fixture with a known secret in every
place the rules cover and asserts none survives in the exported bytes.

## 9. Not in this design

- **Re-driving a live device** (owner: not now). The events track keeps raw, replayable input as a
  by-product, and `recording_export {format: "automobile_plan"}` turns it into an AutoMobile plan
  without driving anything.
- **Instruction-level determinism**, **Perfetto as the primary store**, **publishing recordings to
  the website**: as in the research note.
- **Guest-originated input** (`adb shell input`, accessibility gestures) on Android: it never
  passes through simee. A later `getevent -lt` tap is possible and costs a guest process; not
  proposed here.
- **Multi-device recordings** (a Wear plus phone pair on one timeline): the clock allows it (every
  device's `t` is on the host clock); the layout holds one device per directory. Two recordings
  opened side by side is a later desktop feature.

## 10. Issues

Issue 0 is a spike whose findings decide the transcode and the player; each other issue is self-contained (files, interfaces, tests), merges alone on `main`, and is
`Part of #1031`. `cloud-ready` ones build and test on Linux with no device. Order is the order to
merge in; an issue lists what it needs.

| # | Issue | Labels | Needs |
| --- | --- | --- | --- |
| 0 | [#1063](https://github.com/auto-mobile-oss/simee/issues/1063) record: spike: VideoToolbox VP9 decode and seek, and an ffmpeg source and license per host (do first) | needs-local:device | - |
| 1 | [#1034](https://github.com/auto-mobile-oss/simee/issues/1034) record: the recording clock and wall/guest mappings (sim_core::clock) | cloud-ready | - |
| 2 | [#1035](https://github.com/auto-mobile-oss/simee/issues/1035) record: recording manifest and directory store (sim_recording::recording) | cloud-ready | #1034 |
| 3 | [#1036](https://github.com/auto-mobile-oss/simee/issues/1036) record: events.jsonl, logs, flows and perf track files with a seek index | cloud-ready | #1035 |
| 4 | [#1037](https://github.com/auto-mobile-oss/simee/issues/1037) record: fragmented-MP4 muxer for live H.264 segments (sim_recording::fmp4) | cloud-ready | - |
| 5 | [#1038](https://github.com/auto-mobile-oss/simee/issues/1038) record: move the audit redactor to sim_core::redact and add row redaction | cloud-ready | - |
| 6 | [#1039](https://github.com/auto-mobile-oss/simee/issues/1039) record: one encoder per device, shared by WHIP streams and recorders (sim_encode::hub) | needs-local:device | - |
| 7 | [#1040](https://github.com/auto-mobile-oss/simee/issues/1040) record: record_start, record_stop, record_status, record_mark, recordings, recording, recording_delete (video + manifest) (serialized) | cloud-ready | #1034, #1035, #1036, #1037, #1039 |
| 8 | [#1064](https://github.com/auto-mobile-oss/simee/issues/1064) record: the owner process: owner.lock, owner.sock, record_feed, transcode lock and startup scan, quota (serialized) | cloud-ready | #1040 |
| 9 | [#1041](https://github.com/auto-mobile-oss/simee/issues/1041) record: events track: the dispatcher hook and desktop-direct input (serialized) | cloud-ready | #1040 |
| 10 | [#1042](https://github.com/auto-mobile-oss/simee/issues/1042) record: log parsers (logcat monotonic, unified-log ndjson) and the log tap | cloud-ready | #1036, #1034 |
| 11 | [#1043](https://github.com/auto-mobile-oss/simee/issues/1043) record: live log sources, the guest clock calibration and emu's published vtimer offset | needs-local:device | #1042, #1040 |
| 12 | [#1044](https://github.com/auto-mobile-oss/simee/issues/1044) record: network flows track with monotonic stamps (serialized) | cloud-ready | #1036, #1034, #1040, #1064 |
| 13 | [#1045](https://github.com/auto-mobile-oss/simee/issues/1045) record: perf window copy and attachments (recording_attach, automatic perf records) (serialized) | cloud-ready | #1040, #1034 |
| 14 | [#1046](https://github.com/auto-mobile-oss/simee/issues/1046) record: WebM reader in sim-core (EBML, Cues, duration check) | cloud-ready | - |
| 15 | [#1047](https://github.com/auto-mobile-oss/simee/issues/1047) record: find and probe the host's ffmpeg, optional (was: provision a pinned one) | cloud-ready | #1063 |
| 16 | [#1048](https://github.com/auto-mobile-oss/simee/issues/1048) record: background VP9 + Opus WebM transcode, low priority, atomic (serialized) | cloud-ready | #1047, #1046, #1040 |
| 17 | [#1049](https://github.com/auto-mobile-oss/simee/issues/1049) record: the always-on ring: record_ring, record_save, memory budget, admission (serialized) | cloud-ready | #1040, #1041, #1042, #1044, #1045, #1036, #1064 |
| 18 | [#1050](https://github.com/auto-mobile-oss/simee/issues/1050) record: recording_events and recording_frame (serialized) | cloud-ready | #1036, #1040, #1046, #1047, #1038 |
| 19 | [#1051](https://github.com/auto-mobile-oss/simee/issues/1051) record: recording_export: the method, the bundle format and redaction (formats are separate issues) (serialized) | cloud-ready | #1038, #1050, #1045 |
| 20 | [#1067](https://github.com/auto-mobile-oss/simee/issues/1067) record: recording_export format webm (trim, keyframe-aligned copy) | cloud-ready | #1051, #1046 |
| 21 | [#1068](https://github.com/auto-mobile-oss/simee/issues/1068) record: recording_export format perfetto | cloud-ready | #1051, #1045 |
| 22 | [#1069](https://github.com/auto-mobile-oss/simee/issues/1069) record: recording_export format har | cloud-ready | #1051, #1044 |
| 23 | [#1070](https://github.com/auto-mobile-oss/simee/issues/1070) record: recording_export format automobile_plan | cloud-ready | #1051, #1041 |
| 24 | [#1052](https://github.com/auto-mobile-oss/simee/issues/1052) record: the shared-cursor model (sim_recording::timeline) | cloud-ready | - |
| 25 | [#1053](https://github.com/auto-mobile-oss/simee/issues/1053) desktop: the record button, ring indicator and per-device ring setting | cloud-ready | #1040, #1049, #1041, #1064 |
| 26 | [#1065](https://github.com/auto-mobile-oss/simee/issues/1065) desktop: the Recordings pane (list, open, rename, keep, delete) | cloud-ready | #1040, #1035 |
| 27 | [#1054](https://github.com/auto-mobile-oss/simee/issues/1054) desktop: playback mode, transport and the decoder | cloud-ready | #1040, #1050, #1052, #1048, #1065 |
| 28 | [#1066](https://github.com/auto-mobile-oss/simee/issues/1066) desktop: the timeline: lanes, hover, range select, zoom | cloud-ready | #1050, #1052 |
| 29 | [#1055](https://github.com/auto-mobile-oss/simee/issues/1055) desktop: VideoToolbox decode for the player (H.264 and VP9) and the VP9 availability check | needs-local:device | #1063, #1054 |
| 30 | [#1056](https://github.com/auto-mobile-oss/simee/issues/1056) desktop: Events pane and Logs/Network panes that follow and move the shared cursor | cloud-ready | #1054, #1050, #1052 |
| 31 | [#1057](https://github.com/auto-mobile-oss/simee/issues/1057) record: iOS device audio track (host-timestamped tap, PCM segments) | needs-local:device | #1040, #1048 |
| 32 | [#1058](https://github.com/auto-mobile-oss/simee/issues/1058) record: Android device audio (virtio-snd tee in emu) | needs-local:device | #1040, #1048 |
| 33 | [#1059](https://github.com/auto-mobile-oss/simee/issues/1059) record: benchmarks for the recorder and the ring, and the default-on decision | needs-local:device | #1049, #1048, #1055, #1063 |

The ring's default stays off until the benchmarks issue's rows exist and the owner decides. Everything else merges in the order above, each on its own. The nine issues marked *serialized* edit `crates/sim-api/src/record/`, `catalog.rs`, `schema.rs` and the `docs/api.md` / `docs/mcp.md` tables together: they merge one at a time, each rebased on the last, with the tables and snapshots regenerated, never hand-merged.

