# The recording format

What is in a recording's directory, for a program that reads it without simee. This page describes `schema_version` 1.
How simee makes recordings and the methods that read them are in [api.md](api.md); why the format is as it is, in
[design/record-playback.md](design/record-playback.md).

> **A recording copied as it is holds secrets.** `events.jsonl` has the text that was typed, `network/flows.jsonl` the
> full URLs and the request headers (cookies and tokens among them), and `logs/` whatever the apps logged. `client/` has what
> the program that drove the device sent, less the values it marked secret. The video shows what was on the screen, and
> `audio/` what was heard. To give a recording to somebody else, export it with
> `recording_export {format: "bundle"}`: that is the [redacted form](#the-bundle). Its video and sound can't be redacted.

A recording is yours to keep: [copy it](#copying-a-recording), or export it, to where you want it and for as long as you
want it. simee's own store may delete a recording whose `keep` is `false` when recordings use too much disk.

Recordings made up for tests are in
[`crates/sim-recording/testdata/recordings/v1/`](../crates/sim-recording/testdata/recordings/v1/): the forms of the video,
sound, a take cut off, a save from the ring, a size change, a fold and unknown fields. They don't have every case of this
page: there is no rebuilt manifest among them, for one.

## The directory

```text
manifest.json              what the recording is; read it first
video.webm                 the video (and sound) once it is transcoded
video/                     the video before that
  init.mp4                 the init segment
  init-<seq>.mp4           another, from segment <seq> on, when the picture's size changed
  seg-<seq>.m4s            the media segments, <seq> six digits from 000000
  index.jsonl              a line for each segment
audio/                     the sound before that
  seg-<seq>.pcm            16-bit little-endian PCM, two channels, interleaved, no header
  index.jsonl              a line for each segment
events.jsonl               input, calls, changes of the device, markers
logs/<source>.jsonl        the device's logs
network/flows.jsonl        network flows
perf/samples.jsonl         performance samples
device_state.jsonl         how the device was held
client/<name>.jsonl        lines of the program that drove the device
<track>.idx                beside a track: an index of its times
attachments/<name>         traces and other captures, files or directories
```

Only `manifest.json` is always there. Take the tracks' and attachments' paths from the manifest: these are where simee
writes them now. A path in it is relative, with `/` between its parts; refuse one that is absolute or has a `..` part.

simee's own files may also be there: `manifest.lock`, `live.lock`, `.manifest.json.tmp`, `video.webm.part`, `video.tmp/`
and any other name this page doesn't have. Skip them. They aren't part of the format and may change or go at any time.

`files.jsonl` and `seal.lock` are among them. simee keeps in `files.jsonl` which files are written for good, with their
sizes and checksums, for `recording_files` (#6298). Don't parse it, change it or
copy it: its lines are simee's own, and a line counts only with the checks simee makes of the files as they are now. A
recording without it, or with a damaged one, is as good as any. A copy needs neither file.

`hold.json` says which programs are copying the recording now, and a directory called `.gone-` and more is about to be
deleted. Both are simee's own too.

## Copying a recording

simee promises no retention, so a program that wants a recording for longer copies it. It can do that while the take still
runs: `recording_files {id}` says what can be copied now, and when that is all of it.

**You have the whole recording when an answer says `final: true` and you have copied what it lists**, together with what
the answers before it listed. Until then call again with its `cursor` as `since`: the answer has what is new since then,
and every file that may still change. `state: "complete"` isn't the end: the video may still be waiting for its transcode.

Each file has a `promise`:

| `promise` | What it means | What to do |
|---|---|---|
| `sealed` | It is written and won't change | Copy it once and check its `sha256` |
| `growing` | Its first `bytes` won't change, and more may follow | Copy up to `bytes`; next time add what is new |
| `provisional` | It is whole now, and another may replace it: the manifest, and `perf/samples.jsonl` | Copy it whole each time, or wait until it is sealed |

- Sound segments and attachments are sealed while the take runs, the tracks and logs after it stops. The manifest is
  sealed last.
- The video is sealed while the take runs only when it was started with `video: {transcode: "off"}`: see
  [The video while it records](#the-video-while-it-records). Any other video is listed once, in its final form:
  `video.webm`, or the segments where no transcode will come (no ffmpeg on the host, a failed transcode).
- When a path has another `version` than before, the file was replaced. Drop what you have of it and copy it again.
- What `superseded` names is no longer part of the recording: delete your copy. A `/` at the end means a directory.
- `unreadable` names files the host can't read. `final` doesn't wait for them, so a copy without them is all there is.
- `seal_error` says why the rest can't be sealed, such as a full disk. The recording isn't final until that is put right.
- A recording can still change after `final: true`: a label, a `keep`, an attachment, a late `record_mark` or a client's
  track (`recording_track_import`) is added, or another try gets the sound into `video.webm` and replaces it. The files it
  changed and the manifest are then sealed again, with a higher cursor. `files_cursor` in `record_status` and `recording`
  says so without a listing.

Hold the recording while you copy it, with `record_start {hold_s}` or `recording_hold`. Until `recording_release` or the
end of the hold (1 hour unless you say otherwise, 7 days at most) nothing of it is pruned or deleted. Only the answer that
takes the hold has its id. `record_status` and `recording_files` show everyone its label and its end, so nobody can let go
of another program's hold by mistake. If you lose the id, wait for the end, or delete the recording with `force: true`.

A copy loop in Python, with [simee's client](clients.md). `source` is the recording's directory: `dir` in
`record_start`'s answer, or `recordings/<device>/<id>/` under the performance store's directory.

```python
import hashlib, pathlib, shutil

def copy_recording(client, id, source, to):
    source, to = pathlib.Path(source), pathlib.Path(to)
    hold = client.recording_hold(id=id, ttl_s=3600, label="my copy")["hold"]
    try:
        cursor, versions = 0, {}
        while True:
            answer = client.recording_files(id=id, since=cursor, wait_ms=30000)
            for gone in answer["superseded"]:
                path = to / gone["path"]
                shutil.rmtree(path) if path.is_dir() else path.unlink(missing_ok=True)
            whole = True
            for file in answer["files"]:
                path = to / file["path"]
                path.parent.mkdir(parents=True, exist_ok=True)
                if versions.get(file["path"], file["version"]) != file["version"]:
                    path.unlink(missing_ok=True)
                versions[file["path"]] = file["version"]
                # Only a growing file goes on from what is here already.
                start = path.stat().st_size if file["promise"] == "growing" and path.exists() else 0
                try:
                    with open(source / file["path"], "rb") as f, open(path, "ab" if start else "wb") as out:
                        f.seek(start)
                        left = file["bytes"] - start
                        while left > 0 and (data := f.read(min(left, 1 << 20))):
                            out.write(data)
                            left -= len(data)
                except FileNotFoundError:
                    whole = False
                    continue
                if "sha256" in file:
                    whole &= hashlib.sha256(path.read_bytes()).hexdigest() == file["sha256"]
            if answer["final"] and whole:
                break
            # A checksum that doesn't fit, or a file that is gone: it changed after the answer. Ask for everything again.
            cursor = answer["cursor"] if whole else 0
    finally:
        client.recording_release(id=id, hold=hold)
```

A program on another host, or a page, reads the files over HTTP instead: `simee mcp --http` serves them under the `url` that
a `recording_files` answer has there, with ranges ([mcp.md](mcp.md#a-recordings-files)). Without
`reveal: true` the manifest there is a redacted one, so its length and checksum aren't the listed ones.

A transcode can take longer than an hour: a loop that waits for it calls `recording_hold {id, hold}` now and then, which
starts the time again. A copy that was cut short still opens when it has a `manifest.json`, as far as its files go.

### The video while it records

With `record_start {video: {transcode: "off"}}` the segments in `video/` are the video's final form, and simee never
replaces one: not at the stop, not after a crash, and there is no way to ask for a transcode later. So each is listed as
`sealed` when it is closed, about every 2 s. The segment being written isn't listed.

- **The order and the times** are in `video/index.jsonl`, which is `growing` until the stop: a line for each closed
  segment, with its `t_ns` and its `end_ns`. A line has `init` only where another init segment starts, and that one holds
  for the lines after it too: `init.mp4` until the first. An answer may have a line a moment before its segment: go on with
  the files you have.
- **The screen** is in the manifest's `video.pictures`, by time. It is kept current while such a recording runs, and a
  segment is sealed after the manifest has its picture. When simee couldn't read the segments then, a picture comes with
  a later segment or at the stop, or `video.pictures` is absent: take the final manifest at the end, and the sizes from
  the init segments until then.
- **A segment that a full disk or a crash cut short** isn't listed. After the recording ends `skipped` names it. The
  segments after it go on, and the first of them has an `init` line when the cut one changed the init segment.
- **After the recording ends each segment whose own boxes are whole is listed**, also one without a line in the index: a
  crash or a power loss can take the line, or the whole index. The names and each segment's `tfdt` then say what the
  index would have.
- A take of the stock path (`backend: "stock"`) has no segments before it stops: all of them are sealed after it.
- The sealed segments alone are served over HTTP while it records, without the index and the manifest. Their names give
  the order, `init-<seq>.mp4` holds from segment `<seq>` on, and a segment's `tfdt` is its start.
- Until the recording ends nothing prunes it. Hold it for the time after, as for any other copy.

## Time

Every time in a recording is in nanoseconds from the recording's start, unless its name says otherwise: `t` in a track's
line, `t_ns`, `end_ns`, `span`, `t0_ns` and `t1_ns`. An integer of 64 bits holds one; a 64-bit float is exact to 2^53,
which is about 104 days, so these are safe in JavaScript. Unix times (`clock.origin_unix_ns` and
`clock.snapshots[].unix_ns`) are not: read those as big integers.

To show a wall time for `t`: add `clock.origin_mono_ns`, take the last entry of `clock.snapshots` whose `mono_ns` isn't
later, and add what is left to its `unix_ns`. The wall clock may be set during a recording; `t` doesn't jump then. When
`clock.snapshots` is empty and `clock.origin_unix_ns` is 0, the wall time isn't known: show `t` alone, not a date in 1970.

## The manifest

"Required" means that its object always has the field. Any other field may be absent, and that means it isn't known, or
is `0`, `false` or empty. **Reserved** fields have a meaning and a place, but nothing in simee writes them
yet: don't wait for one, and do read it as described if it is there.

These tables are generated from the types (`cargo xtask docs`), and the same facts are in
[`format-v1.json`](../crates/sim-recording/testdata/format-v1.json) for a program.

<!-- generated:recording-manifest -->
| Field | Type | Required | What it is |
|---|---|---|---|
| `attachments` | list of objects |  | Traces and other captures |
| `audio` | object, or `null` |  | The sound; absent when none was recorded |
| `clock` | object | yes | The recording's clock |
| `device` | object | yes | The device |
| `id` | string | yes | `rec-<UTC yyyymmddThhmmss>-<4 hex>`; the directory's name |
| `keep` | bool |  | `false`: simee may delete it when recordings use too much disk |
| `label` | string, or `null` |  | A name a person gave it |
| `markers` | u64 |  | How many markers `events.jsonl` has |
| `origin` | object | yes | What made the recording |
| `redaction` | object |  | Whether secrets were taken out |
| `schema_version` | u32 | yes | The version of this format |
| `simee_version` | string | yes | The simee that made the recording |
| `span` | object |  | The recording's start and end |
| `state` | `recording`, `finalizing`, `complete`, `partial` | yes | `recording` and `finalizing` while it is made, `complete`, or `partial` when it was cut off or a write failed |
| `tracks` | object |  | The tracks there are |
| `transcode_off` | bool |  | The video stays segments |
| `video` | object, or `null` |  | The video; absent until its first keyframe |
| `warnings` | list of strings |  | What went wrong or is missing: `<word>` or `<word>:<detail>` |

### `attachments`, each entry

| Field | Type | Required | What it is |
|---|---|---|---|
| `kind` | string | yes | What it is: `perfetto`, `xctrace`, `hprof` and others |
| `name` | string | yes | Its name |
| `path` | string | yes | `attachments/<name>`, a file or a directory |
| `record_id` | string, or `null` |  | Its entry in simee's performance store |
| `source` | string |  | `signposts` when the capture holds the app's signposts; absent otherwise |
| `t0_ns` | u64 | yes | Where it starts |
| `t1_ns` | u64 | yes | Where it ends |

### `audio`

| Field | Type | Required | What it is |
|---|---|---|---|
| `bitrate_bps` | u64 |  | The Opus bitrate |
| `codec` | string | yes | `pcm` or `opus` |
| `offset_ms` | u32, or `null` |  | How much later than the app played it the sound is in the track. Nothing is shifted by it |
| `sample_rate` | u32, or `null` |  | The PCM's rate; a line of `audio/index.jsonl` says its own |
| `state` | `segments`, `transcoding`, `webm`, `failed` | yes | `segments`: PCM in `audio/`. `webm`: in the WebM |

### `clock`

| Field | Type | Required | What it is |
|---|---|---|---|
| `base` | string | yes | `host-monotonic` |
| `guest` | object, or `null` |  | How an Android device's own clock was mapped. simee drops a field it doesn't know here when it writes the manifest |
| `guest.kind` | `adb-pair` | yes | How it was read |
| `guest.monotonic_pair` | object, or `null` |  | The pair of readings that log times were mapped by. simee drops a field it doesn't know here when it writes the manifest |
| `guest.monotonic_pair.bracket_ns` | u64 | yes | How long the reading took; the pair is right to half of it |
| `guest.monotonic_pair.guest_ns` | u64 | yes | The device's monotonic clock |
| `guest.monotonic_pair.host_mono_ns` | u64 | yes | The host's, then |
| `guest.monotonic_pair.reads` | u32 | yes | How many readings it is the best of |
| `guest.stop_pair` | object, or `null` |  | The same reading at the end. simee drops a field it doesn't know here when it writes the manifest |
| `guest.stop_pair.bracket_ns` | u64 | yes | How long the reading took |
| `guest.stop_pair.guest_ns` | u64 | yes | The device's monotonic clock |
| `guest.stop_pair.host_mono_ns` | u64 | yes | The host's, then |
| `guest.stop_pair.reads` | u32 | yes | How many readings it is the best of |
| `guest.vtimer` | object, or `null` |  | The hypervisor's own relation of the two clocks. simee drops a field it doesn't know here when it writes the manifest |
| `guest.vtimer.cntfrq_hz` | u64 | yes | Ticks a second |
| `guest.vtimer.offset_ticks` | u64 | yes | Host ticks less guest ticks |
| `guest.vtimer.timebase` | object | yes | Nanoseconds a host tick, as a fraction. simee drops a field it doesn't know here when it writes the manifest |
| `guest.vtimer.timebase.denom` | u32 | yes | Its denominator |
| `guest.vtimer.timebase.numer` | u32 | yes | Its numerator |
| `origin_mono_ns` | u64 | yes | That clock at `t` 0 |
| `origin_unix_ns` | u64 | yes | Unix time at `t` 0 |
| `snapshots` | list of objects |  | Both clocks read together, in order; the first is the origin. simee drops a field it doesn't know here when it writes the manifest |
| `snapshots[].mono_ns` | u64 | yes | The host clock |
| `snapshots[].unix_ns` | u64 | yes | Unix time then |
| `source` | string | yes | The host clock that was read |

### `device`

| Field | Type | Required | What it is |
|---|---|---|---|
| `displays` | list of objects |  | The screens of a foldable, `outer` first; absent on a device with one, and where they couldn't be read |
| `displays[].height` | u32 | yes | The panel's pixels, held naturally |
| `displays[].name` | string | yes | `inner` or `outer` |
| `displays[].width` | u32 | yes | The panel's pixels, held naturally |
| `external` | bool |  | The video is of the device's external display; absent when it is of its own screen |
| `form_factor` | `phone`, `tablet`, `foldable`, `watch`, `tv`, `auto`, `vision`, or `null` |  | The form factor; `null` when it isn't known |
| `id` | string | yes | Its simulator UDID, or its adb serial |
| `name` | string |  | Its name |
| `platform` | `android`, `ios`, or `null` |  | The platform; `null` when it isn't known |
| `runtime` | string, or `null` |  | The system's version |
| `screen` | object, or `null` |  | The screen in use at the start |
| `screen.height` | u32 | yes | Pixels |
| `screen.scale` | f64 | yes | Pixels per point or dp |
| `screen.width` | u32 | yes | Pixels |
| `sub_platform` | `ios`, `ipados`, `watchos`, `tvos`, `visionos`, `carplay`, `android`, `wearos`, `androidtv`, `automotive`, `androidxr`, or `null` |  | The system it runs; `null` when it isn't known |

### `origin`

| Field | Type | Required | What it is |
|---|---|---|---|
| `kind` | `manual`, `ring_save`, `trigger` | yes | `manual`: someone started it. `ring_save`: saved from the running ring. `trigger` is reserved |
| `reason` | string, or `null` |  | Why, in the words of whoever saved it |

### `redaction`

| Field | Type | Required | What it is |
|---|---|---|---|
| `omitted` | list of strings |  | What of the recording isn't in the bundle: paths, a directory for all that is in it |
| `omitted_why` | map of strings |  | Why, for each path in `omitted`: see [The bundle](#the-bundle) |
| `rules` | u32 |  | The version of the redaction rules |
| `state` | string | yes | `raw`, or `redacted` in a bundle |
| `tracks` | list of strings |  | The tracks that were redacted |

### `span`

| Field | Type | Required | What it is |
|---|---|---|---|
| `t0_ns` | u64 | yes | 0 |
| `t1_ns` | u64 | yes | Where it ends |

### `tracks`

| Field | Type | Required | What it is |
|---|---|---|---|
| `client` | list of objects |  | Lines from the program that drove the device, one entry a track |
| `client[].color` | string, or `null` |  | `#rrggbb` |
| `client[].count` | u64 |  | Its lines; while the recording runs it may be behind the file |
| `client[].file` | string | yes | Its file |
| `client[].label` | string, or `null` |  | A title for it |
| `client[].name` | string | yes | The track's name: lowercase letters, digits, `_` and `-` |
| `client[].redacted_fields` | u64 |  | How many secret values were left out; it may be behind as `count` may |
| `device_state` | object, or `null` |  | The hinge, posture and screen over time |
| `device_state.count` | u64 |  | Its lines |
| `device_state.file` | string | yes | Its file |
| `device_state.source` | string |  | What the device was read with: `console` or `pose_log`; each row's `src` says it field by field |
| `events` | object, or `null` |  | Calls, input and markers |
| `events.count` | u64 |  | Its lines |
| `events.file` | string | yes | Its file |
| `logs` | list of objects |  | The device's logs, one entry a source |
| `logs[].clock` | string |  | The clock `src_t` is on, and with it its unit: `guest-monotonic`, `host-wall` or `host-ticks` (see "A log line's own stamp") |
| `logs[].count` | u64 |  | Its lines |
| `logs[].file` | string | yes | Its file |
| `logs[].source` | string | yes | `logcat` or `unified-log` |
| `network` | object, or `null` |  | Network flows |
| `network.bodies` | bool |  | *Reserved.* Always `false`: no body is kept |
| `network.count` | u64 |  | Its lines |
| `network.dropped` | u64 |  | Flows that never reached the recording |
| `network.file` | string | yes | Its file |
| `network.kind` | string, or `null` |  | `inspect`: some requests were decrypted. `proxy`: none were, or it is a ring save, which doesn't say |
| `perf` | object, or `null` |  | Performance samples |
| `perf.file` | string | yes | Its file |
| `perf.metrics` | list of strings |  | The metrics in it; empty when they aren't known |

### `video`

| Field | Type | Required | What it is |
|---|---|---|---|
| `backend` | string |  | `stock` when the platform's own tool made the video; absent otherwise |
| `bitrate_min_bps` | u64, or `null` |  | *Reserved.* Always `null` |
| `bytes` | u64 |  | The video's size |
| `codec` | string | yes | `h264` in segments, `vp9` in a WebM |
| `file` | string, or `null` |  | The WebM, once there is one |
| `fps_max` | u32 |  | The most frames a second |
| `height` | u32 |  | As `width` |
| `keyframe_interval_ms` | u32 |  | How often the live H.264 encoder was asked for a keyframe. It says nothing of the WebM |
| `max_size` | u32 |  | Its longest side |
| `max_size_requested` | u32 |  | The longest side that was asked for |
| `offset_ns` | u64 |  | The first frame's `t` |
| `pictures` | list of objects |  | The picture's size and screen over time, each until the next. Absent when the size never changed and the screen isn't known |
| `pictures[].display` | string, or `null` |  | Which of `device.displays` it shows; absent when that isn't certain |
| `pictures[].height` | u32 | yes | Its size in the segments |
| `pictures[].rect` | object, or `null` |  | Where it lies in the WebM's frame, maybe smaller than its size; absent while the video is segments |
| `pictures[].rect.height` | u32 | yes | Pixels |
| `pictures[].rect.width` | u32 | yes | Pixels |
| `pictures[].rect.x` | u32 | yes | Pixels from the left |
| `pictures[].rect.y` | u32 | yes | Pixels from the top |
| `pictures[].t_ns` | u64 | yes | Its first frame's `t`, exactly as the file with the video gives it |
| `pictures[].width` | u32 | yes | Its size in the segments |
| `shared_encoder` | bool |  | A live stream used the same encoder |
| `state` | `segments`, `transcoding`, `webm`, `failed` | yes | Which form it has: see "Which video to play" |
| `tfdt_base_ns` | u64 |  | What to take off a segment's own times to get `t` |
| `transcode` | object, or `null` |  | What made, or will make, the WebM |
| `transcode.preset` | string |  | `size`, `fast` or `off` |
| `transcode.seconds` | f64 |  | How long it took |
| `transcode.tool` | string |  | The program, once it ran |
| `width` | u32 |  | The WebM's frame, pixels. For segments the first picture's size; in a ring save, the picture's when the ring began. 0 when it isn't known |
<!-- /generated -->

### `state`

A recording whose `state` is `recording` or `finalizing` is still being made, or was when its recorder died. One that is
`partial` was cut off, or a file couldn't be written to its end; `warnings` says which. Read a `partial` one as far as it
goes:

- The last line of any `.jsonl` file may be cut short. Skip a last line that isn't JSON.
- The counts in the manifest may be 0. Count the lines.
- A segment without a line in `index.jsonl` may be cut short. Leave it out unless its boxes end where the file does.
- An `.idx` may be missing, short or have a cut last entry.

### A rebuilt manifest

When a recording's manifest was lost or cut short, simee makes a new one from the files. `warnings` then has
`manifest_rebuilt` and `clock_unknown`, `state` is `partial`, and what the files don't say is empty or 0:

- **There is no wall time.** `clock.source` is `unknown`, `clock.origin_mono_ns` and `clock.origin_unix_ns` are 0, and
  `clock.snapshots` is empty.
- **The video's times may be off against the tracks'.** `video.offset_ns` and `video.tfdt_base_ns` are 0, whatever they
  were. For segments, take the base from the files: the first segment's `tfdt` as nanoseconds, less its `t_ns` in
  `video/index.jsonl`, or 0 if that is negative (`tfdt` is cut down to a tick). In a WebM the first frame's `t` is lost: its frames show early by that much.
- **Segments that were sealed stay.** `transcode_off` is then `true`, whatever it was, so that nothing replaces what a
  program may have copied.
- **The device is only an id.** Its platform is `null`, and `video.width` and `video.height` are 0.
- **An attachment's `kind` is `unknown`**, and its `t0_ns` and `t1_ns` are 0, which isn't when it was made.
- `logs[].clock` is empty, so the unit of `src_t` isn't known.

## The video

### Which video to play

`video.state` says it. A recording can be in any of these states for good, for instance when there is no ffmpeg:

| `video.state` | Play | What else to know |
|---|---|---|
| `segments` | `video/` | Not transcoded yet, or never will be (`transcode_off`) |
| `transcoding` | `video/` | A transcode runs, or was cut off. A `video.webm.part` isn't a video |
| `webm` | `video.file` | `video/` may still be there for a moment, or after a crash, with the same frames. `audio/` may stay: see [The sound](#the-sound) |
| `failed` | `video/` | `warnings` has `transcode_failed:<why>` |

When the file the state names isn't there, try the other form. Without `video` in the manifest there is no video to play.
Either nothing was on the screen before the recording ended, or there was a video that simee didn't get: then `state`
is `partial`, and `warnings` has `error:<why>` when it couldn't be fetched or cut, or `crashed:<why>` when the recorder was
killed first.

### Segments

Fragmented MP4 with H.264, a `moof` and an `mdat` in each segment. Each starts with a keyframe and is about 2 s long.
[`video/index.jsonl`](#videoindexjsonl) has a line for each, in order.

- **A frame's time** is its time in the file (`tfdt`, and the durations before it in `trun`) less `video.tfdt_base_ns`.
  In a recording that was started, that base is 0. In one saved from the ring (`origin.kind` `ring_save`) the segments
  keep the ring's times, so it is large. A [rebuilt manifest](#a-rebuilt-manifest) has 0 for both.
- **Times are cut down to ticks** of the file's timescale, 90 kHz: up to 12 µs before the frame's true time.
- **When `init` changes, the decoder has to be set up again.**
- **Always take the picture's size from the SPS**, for `init.mp4` too. The width and height boxes (`avc1`, `tkhd`) keep the
  size of the first picture that was encoded. In a save from the ring that is the picture when the ring began, which may be
  long before the save: after a turn or a fold, `init.mp4`'s boxes, `video.width` and `video.height` are all that old size.

### WebM

VP9, and Opus when there is sound. The picture's size is the file's.

- **A frame's time** is its time in the file plus `video.offset_ns`: the file starts at the first frame, which comes a
  little after the recording's start.
- **Times are rounded to a millisecond**, so a frame can be up to 0.5 ms before or after its time in a track. Compare with
  that much room. `video.pictures` needs none: see [The pictures](#the-pictures).
- **Keyframes are up to 60 frames apart**, which is 2 s at 30 frames a second and longer when the screen was still.
  `video.keyframe_interval_ms` is the segments' and says nothing here. Seek with the file's Cues.
- **Frames come when the screen changes**, so the time between two varies. Hold a frame until the next.
- When the picture's size changed, each picture is centered on black in one frame. A foldable's frame is as wide and as
  high as its widest and highest picture, so none is shrunk; a phone that turned keeps its first picture's size, and the
  turned one is shrunk to fit. A picture is never enlarged.

### Colors

Every video simee writes is BT.709: its primaries and matrix, sRGB's transfer curve, limited range (black is 16, white
235). In ITU-T H.273's numbers that is primaries 1, transfer 13, matrix 1. The H.264 SPS, the MP4's `colr` box (`nclx`), the
WebM's color element (0x55B0) and the VP9 keyframes' header all say so, whichever host made the recording.

- **Recordings from before simee#6476 may say nothing.** A Mac's segments had no label, and neither had the WebM made from
  them. Their samples are the ones above, so read a video without a label as this one. Most players take BT.601 for a small
  video without one, and show a red of 255 as 235. simee reads them right, and a WebM or MP4 it exports says its colors.
- **An MP4 or a WebM that says other colors** is to be read as it says.

Why sRGB's curve, and not BT.709's: a device's screen holds sRGB values, and some players convert when the label says
otherwise. 16 greys from 0 to 255, sent as the same samples under each label, as MP4 (H.264) and WebM (VP9), on
macOS 27.3 on 2026-12-31:

| Player | Labeled BT.709's curve | Labeled sRGB's curve |
|---|---|---|
| AVFoundation (QuickTime Player's engine), MP4 and ProRes | up to 12 levels too light (68 shows as 77, 85 as 96) | within 1 |
| WebKit (Safari's engine), MP4 and WebM | the same as AVFoundation | within 1 |
| Chrome 159, MP4 and WebM | exact | exact |

Firefox wasn't measured.

What a video doesn't keep:

- **Wide color.** A simulator's screen calls itself Display P3 and holds sRGB values as they are, so simee takes the values
  and not the label. A Display P3 color an app draws is neither labeled nor carried.
- **Sharp colored lines.** The video has one color sample for each 2x2 pixels (4:2:0), so thin colored text is softer than on
  the screen. simee's own conversion (Linux) takes the four pixels' mean; VideoToolbox (Mac) takes the upper row's, so a
  colored line one pixel high can lose its color or spread it. The ProRes 4:4:4 master keeps every pixel's color.

### The pictures

A device that turns or folds changes the picture's size. `video.pictures` says from when each picture shows, its size, and
which screen of a foldable it is.

- **A frame belongs to the last picture whose `t_ns` is at or before the frame's own time**, compared exactly: `t_ns` is the
  time of the picture's first frame as the file with the video gives it. The transcode writes the WebM's times over the
  segments', so take `t_ns` for the form that `video.state` names.
- **Crop a WebM's frame to `rect`** to show the picture without its bars. Without `video.pictures` the whole frame is the
  picture; an older recording of a device that turned has bars that nothing describes.
- **`display` is left out when it isn't certain.** It is there when `device.displays` has one screen of the picture's shape,
  or when the manifest has no screens, the video kept one shape and its device-state track says one screen throughout.
- **`device.displays` are the panels' pixels, held naturally**; a picture is scaled and may be turned, so compare shapes, not
  pixels. An Android emulator's are its AVD's (`hw.lcd.*`, `hw.displayRegion.0.1.*`), an iPhone Duo's its two framebuffers'.
- **A stock take (`video.backend`) names no picture.** The platform's recorder fits whichever screen shows into the size it
  began with, so the picture's shape doesn't say which one it is. `device.displays` is there all the same.
- While a recording runs, `video.pictures` is absent, unless its transcode is off: then it has every closed segment's
  picture, and `display` only by `device.displays`. Without it take the sizes from the init segments. It can be completed
  at the stop, so a copy goes by the final manifest.

## The sound

`audio.state` says where it is: `webm` in the WebM's Opus track, `segments` in `audio/`. Go by it and not by
`video.state`: a WebM without sound can have its sound in `audio/`, for good. `warnings` then has `audio_kept:<why>`, for
instance when ffmpeg has no Opus encoder.

A PCM segment's line says when it starts and at what rate. Time without a segment is a gap: play silence. A device's
rate can change, so take each line's own.

`audio.offset_ms` is how much later than the app played it the sound is in the track, where that was measured. Nothing has
been shifted. To bring sound and picture closer together, play the sound that much earlier.

## The tracks

A track is a text file in UTF-8 with a JSON object on each line and `t` as its first key. Lines are nearly in the order of
`t`, not strictly: a flow is written when it ends. Sort them if you need the order.

<!-- generated:recording-lines -->
### `audio/index.jsonl`

| Field | Type | Required | What it is |
|---|---|---|---|
| `rate` | u32 |  | Frames a second; 48000 when absent |
| `samples` | u64 | yes | Its frames: a sample for each of the two channels |
| `seq` | u64 | yes | The segment `audio/seg-<seq, six digits>.pcm` |
| `t_ns` | u64 | yes | Its first sample's time |

### `client/<name>.jsonl`

| Field | Type | Required | What it is |
|---|---|---|---|
| `args` | any |  | What a `call` was given |
| `at` | i64, or `null` |  | The program's own time, when `t` had to be another |
| `body` | string, or `null` |  | The text |
| `d` | i64, or `null` |  | How long it took, as the program said: it may pass the recording's end |
| `data` | any |  | Anything else the program sent |
| `error` | string, or `null` |  | Why it failed |
| `id` | string, or `null` |  | The `span`'s or `call`'s own name in this track; in an `end`, the one it closes |
| `kind` | string |  | `point`, `span`, `text`, `call` (of a tool), `log`, or `end`, which closes an open `span` or `call` |
| `level` | string, or `null` |  | A `log`'s: `trace`, `debug`, `info`, `warn`, `error` or `fatal` |
| `ok` | bool, or `null` |  | Whether it went well |
| `open` | bool |  | `true` when its end wasn't known: a later `end` with its `id` says it, or nothing does |
| `parent` | string, or `null` |  | The `id` of the `span` or `call` it is inside |
| `redacted` | list of strings |  | JSON pointers to the values of this line that the program marked secret: `[redacted]` is there instead |
| `result` | any |  | What a `call` gave back |
| `role` | string, or `null` |  | Who said a `text`, in the program's own word |
| `source` | string, or `null` |  | What a `log` came from |
| `t` | i64 | yes | When; for a `span` or `call`, when it began |
| `title` | string, or `null` |  | A short name for it, such as the tool's |

### `device_state.jsonl`

| Field | Type | Required | What it is |
|---|---|---|---|
| `angle` | f64, or `null` |  | The hinge's angle in degrees, to a tenth: 0 closed, 180 flat |
| `display` | string, or `null` |  | The screen that shows: `outer`, `inner` or `both` |
| `moving` | bool |  | `true`: the hinge moves from here to the next row. The row where it rests hasn't got it |
| `posture` | string, or `null` |  | `closed`, `half_open`, `open`, `flipped`, `tent`, or `unknown`: one that is none of these |
| `rotation` | u16, or `null` |  | Degrees clockwise from the natural orientation: 0, 90, 180 or 270 |
| `screen` | string, or `null` |  | `on`, `off`, or `locked`: on, at the lock screen |
| `src` | object |  | Where the angle and the display were read |
| `src.angle` | string, or `null` |  | `console` (the emulator's), `pose_log` (the simulator's log), `call` (simee's own `fold`), or `lit`: inferred from the screen that is lit, so closed or open only |
| `src.display` | string, or `null` |  | `console` or `lit` |
| `state` | string, or `null` |  | The device's own name for its posture |
| `t` | i64 | yes | From when, until the next row |
| `unknown` | bool |  | `true`: the device couldn't be read from here to the next row. The row has nothing else |

### `events.jsonl`

| Field | Type | Required | What it is |
|---|---|---|---|
| `args` | any |  | The call's own parameters; a marker's `label` |
| `d` | i64, or `null` |  | How long it took, nanoseconds |
| `ok` | bool, or `null` |  | Whether the call worked |
| `src` | string | yes | Who did it: `api`, `desktop`, `display`, `mcp`, or `guest` for the device itself |
| `t` | i64 | yes | When it began |
| `track` | string | yes | `input`, `device`, `app` or `marker` |
| `type` | string | yes | What it was: the call's name, or `marker` |

### `logs/<source>.jsonl`

| Field | Type | Required | What it is |
|---|---|---|---|
| `lvl` | string | yes | `V`, `D`, `I`, `W`, `E` or `F` |
| `msg` | string | yes | The message, which may have line breaks |
| `pid` | i64 | yes | The process |
| `src_t` | i64, or `null` |  | The source's own stamp. Its unit is its clock's, which `tracks.logs[].clock` names |
| `t` | i64 | yes | When it was logged |
| `tag` | string | yes | The tag, or the subsystem and category |

### `network/flows.jsonl`

| Field | Type | Required | What it is |
|---|---|---|---|
| `bytes_in` | u64 |  | Bytes the device received |
| `bytes_out` | u64 |  | Bytes it sent |
| `clipped` | bool |  | `true` when it began before the recording; `t` is 0 then |
| `closed` | bool |  | `true` in the second line of a WebSocket, written when it closed |
| `end` | i64 |  | When it ended |
| `headers` | map of strings |  | The request's headers |
| `http_version` | string, or `null` |  | *Reserved.* The HTTP version |
| `method` | string | yes | The HTTP method |
| `seq` | u64 |  | The flow's number; a WebSocket's two lines have the same |
| `status` | u16, or `null` |  | The status; absent without an answer |
| `t` | i64 | yes | When it began |
| `ttfb_ms` | f64, or `null` |  | Milliseconds to the first byte of the answer |
| `url` | string | yes | The URL, or a tunnel's `host:port` |

### `perf/samples.jsonl`

| Field | Type | Required | What it is |
|---|---|---|---|
| `m` | string | yes | The metric |
| `t` | i64 | yes | When |
| `v` | f64 | yes | Its value, in the metric's unit |

### `video/index.jsonl`

| Field | Type | Required | What it is |
|---|---|---|---|
| `bytes` | u64 | yes | The file's size |
| `end_ns` | u64 | yes | Where the next would start |
| `idr_t_ns` | list of u64 | yes | Its keyframes' times |
| `init` | string |  | The init segment from here on; `init.mp4` before the first line that has one |
| `samples` | u32 | yes | Its frames |
| `seq` | u32 | yes | The segment `video/seg-<seq, six digits>.m4s` |
| `t_ns` | u64 | yes | Its first frame's time |
<!-- /generated -->

### A log line's own stamp

`src_t` is the source's stamp as it gave it, kept so that `t` can be worked out again. To show or sort lines, use `t`. The
unit of `src_t` depends on the log's `clock` in the manifest:

| `clock` | `src_t` |
|---|---|
| `guest-monotonic` | Nanoseconds of the Android device's monotonic clock |
| `host-wall` | Nanoseconds since 1970 |
| `host-ticks` | **Ticks, not nanoseconds**, of the Mac's continuous clock (`mach_continuous_time`), as the unified log stamps its lines. One is 125/3 ns on Apple silicon and 1 ns on Intel; the recording doesn't say which. This clock runs on while the Mac sleeps, `clock.base` doesn't |

### A WebSocket's two lines

A WebSocket has two lines in `network/flows.jsonl` with the same `seq` and `t`: one when it opens, and one when it closes,
with `closed` and the whole socket's bytes and `end`. Keep the closed one.

### The metrics

<!-- generated:recording-metrics -->
| Metric | Unit | What it is |
|---|---|---|
| `frames.fps` | frames/s | Frames the device showed in the last second |
| `frames.long` | frames | Frames of that second that took over 1.5 screen refreshes while something moved |
| `cpu.pct` | % of a core | Host CPU of the simulator or emulator since the sample before; over 100 with several cores busy |
| `mem.footprint` | bytes | Host memory of the simulator or emulator |
<!-- /generated -->

`frames.fps` and `frames.long` come about once a second. `cpu.pct` and `mem.footprint` are there only when simee's
performance sampler ran beside the recording.

### How the device was held

`device_state.jsonl` has the hinge, posture, rotation and screens of a device. Emulators of Android
foldables and the iPhone Duo have it. A device without a hinge hasn't, nor has a stock take: its video's times aren't
exactly the recording clock's, so a fold would be placed at the wrong frame.
`scene_record` and `scene_render` fold the 3D body by it.

- Each row is the whole state until the next row. A field that isn't there isn't known; `moving` and `unknown` are then
  `false`. The first row may come a moment after `t` 0: what was before it isn't known.
- While `moving` is `true`, draw the angle as a straight line to the next row. Rows for the angle alone come at most ten a
  second.
- A row with `unknown` is a gap: don't carry the state before it over it. `warnings` then has `gap:device_state`.
- A word you don't know in `display`, `posture` or `screen` is from a newer simee: take it as not known.

### Lines of the program that drove the device

An agent's messages and tool calls, a test's steps or an app's own log, which a program adds with `record_track_append`
and `recording_track_import` ([api.md](api.md)). Each entry of `tracks.client` is one track, with the fields of
[`client/<name>.jsonl`](#clientnamejsonl).

- A `span` or `call` with `open` ends at the later `end` line with its `id`. That line's `ok`, `result`, `error`, `data`
  and `redacted` belong to it too; when both lines have `data`, show both. Without an `end` it was never closed: draw it to the recording's end. An `id` may be
  used again once it is closed.
- The lines are in the order of `t`. When a line has `at`, that is when it happened: the program sent it late, or its time
  was a little after the recording's now or end.
- A value the program marked secret was never written. The same text elsewhere in the line, unmarked, was.
- Skip a `kind` you don't know, or show its line as it is.
- simee's timelines nest spans and calls by their times, not by `parent`: one that outlives its `parent` is drawn beside
  it.
- In a bundle or a page of rows an `end` may have no open line before it, or an open line no `end` after it: the other is
  outside the range. Skip that `end`.

While a recording runs, `count` and `redacted_fields` may be behind the file. `client/.*.jsonl`, `.idx` and `.lock` are an
import's work files: ignore them.

### The index files

`events.idx` is for `events.jsonl`, and so on. An entry is 16 bytes: `t` as a signed 64-bit integer and the byte offset of
a line as an unsigned one, both little-endian. There is one for the first line and then at least one every 256 lines or
1 s, each with the largest `t` so far. To read from a time, take the last entry before it and read on from its offset.

An index is only a shortcut: reading the track from its start gives the same lines. Do that when it is missing, when its
size isn't a multiple of 16, or when an offset lies past the end of the track.

## What a reader must do with what it doesn't know

Version 1 still grows: a newer simee may write what this page doesn't have. A reader copes with that if it does this:

| What | Do |
|---|---|
| A `schema_version` above the one you know | Refuse the recording, name its `simee_version`, and change nothing in it |
| A field you don't know, in the manifest or a line | Skip it. If you write the manifest again, keep it |
| A track you don't know, in `tracks` or an `.jsonl` file | Skip it |
| An event `track`, `type` or `src` you don't know | Keep the line; show it as it is |
| An attachment `kind` you don't know | Offer the file, or skip it |
| A warning you don't know | Show it. Only the word before the first `:` is meant for a program |
| A metric you don't know | Show it without a unit |
| An entry of a reserved list that you can't read | Skip that entry, not the recording |

How simee handles its versions today, which is no promise for later ones:

- A new word of an enum (the fields whose type is a list of words) gets a new `schema_version`. So does a field that is
  taken away, gets another type, or is new and required. A test compares the types with `format-v1.json` for that.
- simee reads a recording of its own version or an older one, and leaves a newer one untouched.

## The bundle

`recording_export {format: "bundle"}` writes a tar file (ustar) with the recording under `<id>/`. It is a recording as
described here, with these differences:

- In `events.jsonl`, `logs/`, `network/flows.jsonl` and `client/`, typed text, tokens, passwords, cookies and secret URL parameters
  are replaced, and `redaction` says so: `state` `redacted`, the version of the `rules`, and the `tracks`. With
  `reveal: true` nothing is replaced and `state` stays `raw`.
- Home folders are `~`, unless `reveal: true`.
- It has one form of the video, the one `video.state` says. The sound is in the WebM or in `audio/`, as `audio.state`
  says. Neither can be redacted.
- `video`, `audio` and `tracks` in its manifest say what it holds, also where the recording's own manifest didn't: a
  recording that was cut off, or whose manifest was rebuilt, may have a track, a video or sound that its manifest doesn't
  name.
- `network.bodies` is `false`.
- There are no `.idx` files, and none of simee's own files. Of `video/` and `audio/` it has the index, `init*.mp4`,
  `seg-*.m4s` and `seg-*.pcm`.
- A range or a very long track leaves lines out (`device_state.jsonl` keeps the last line from before the range,
  and a `client/` track the line that opens a `span` or `call` together with its `end` when any of it is in the range),
  and `count` and `redacted_fields` are what the bundle holds. That lines were cut, and that the video and the sound aren't redacted, is in the
  `warnings` of the export's answer, not in the bundle.

### Left out, or missing

What the manifest of a bundle names is in the bundle. A path in `redaction.omitted` isn't, and nothing else in the
manifest names it. The one exception is a segment that was lost: `video/index.jsonl` or `audio/index.jsonl` still has its
line, and an index that was lost is in `omitted` while its segments are in the bundle. `redaction.omitted_why` has the
reason for each path:

| Reason | What it means |
|---|---|
| `not_redactable` | An attachment, which may hold secrets. With `reveal: true` it is in |
| `not_storable` | A part of an attachment that is a link or a pipe, or has too long a name or too many bytes for the tar file |
| `duplicate` | The same video or sound is in the bundle in its other form. Nothing is lost |
| `unsupported` | A track that simee doesn't put in a bundle yet: `network/bodies/`, and `client/` in a bundle of an older simee |
| `unknown` | A track of a newer simee, or a file that the manifest doesn't name |
| `missing` | The recording's manifest, or the index of its video or sound, named it, but the recording hadn't got it either: it was lost before the export |

So, for a file you look for:

- **In `omitted` with any reason but `missing`: left out.** The recording has it. Ask whoever made the bundle.
- **In `omitted` as `missing`: lost.** The recording hasn't got it.
- **Not in `omitted`, and nothing in the manifest names it:** the recording never had it.
- **Named in the manifest and not in the tar file:** the tar file is damaged or was changed. Don't take it for a gap in the
  recording.

A file or directory that is there and can't be read is not `missing`: the export fails.

A bundle that was unpacked and exported again keeps what the first one left out in `omitted`, with its reasons, but for
what is in the new bundle.

A directory in `omitted` stands for all that is in it. A bundle that has `omitted` and no `omitted_why` was written by an
older simee: it names attachments, `client/` and `device_state.jsonl` that were left out, but not a missing `audio/`. Exported again by this simee, those paths still have no reason.
