# The recording format

What is in a recording's directory, for a program that reads it without simee. This page describes `schema_version` 1.
How simee makes recordings and the methods that read them are in [api.md](api.md); why the format is as it is, in
[design/record-playback.md](design/record-playback.md).

> **A recording copied as it is holds secrets.** `events.jsonl` has the text that was typed, `network/flows.jsonl` the
> full URLs and the request headers (cookies and tokens among them), and `logs/` whatever the apps logged. The video
> shows what was on the screen, and `audio/` what was heard. To give a recording to somebody else, export it with
> `recording_export {format: "bundle"}`: that is the [redacted form](#the-bundle). Its video and sound can't be redacted.

A recording is yours to keep: copy its directory, or export it, to where you want it and for as long as you want it.
simee's own store may delete a recording whose `keep` is `false` when recordings use too much disk.

Recordings made up for tests, one for each case named here, are in
[`crates/sim-recording/testdata/recordings/v1/`](../crates/sim-recording/testdata/recordings/v1/). A reader that reads
all of them reads what simee writes.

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
<track>.idx                beside a track: an index of its times
attachments/<name>         traces and other captures, files or directories
```

Only `manifest.json` is always there. Take the tracks' and attachments' paths from the manifest: these are where simee
writes them now. A path in it is relative, with `/` between its parts; refuse one that is absolute or has a `..` part.

simee's own files may also be there: `manifest.lock`, `live.lock`, `.manifest.json.tmp`, `video.webm.part`, `video.tmp/`
and any other name this page doesn't have. Skip them. They aren't part of the format and may change or go at any time.

## Time

Every time in a recording is in nanoseconds from the recording's start, unless its name says otherwise: `t` in a track's
line, `t_ns`, `end_ns`, `span`, `t0_ns` and `t1_ns`. An integer of 64 bits holds one; a 64-bit float is exact to 2^53,
which is about 104 days, so these are safe in JavaScript. Unix times (`clock.origin_unix_ns` and
`clock.snapshots[].unix_ns`) are not: read those as big integers.

To show a wall time for `t`: add `clock.origin_mono_ns`, take the last entry of `clock.snapshots` whose `mono_ns` isn't
later, and add what is left to its `unix_ns`. The wall clock may be set during a recording; `t` doesn't jump then.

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
| `state` | `recording`, `finalizing`, `complete`, `partial` | yes | `recording` and `finalizing` while it is made, `complete`, or `partial` when its recorder died |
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
| `displays` | list of objects |  | *Reserved.* The screens of a device with two |
| `displays[].height` | u32 | yes | *Reserved.* The panel's pixels, held naturally |
| `displays[].name` | string | yes | *Reserved.* `inner` or `outer` |
| `displays[].width` | u32 | yes | *Reserved.* The panel's pixels, held naturally |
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
| `omitted` | list of strings |  | What the bundle left out |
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
| `client` | list of objects |  | *Reserved.* Lines from the program that drove the device, one entry a track |
| `client[].color` | string, or `null` |  | *Reserved.* `#rrggbb` |
| `client[].count` | u64 |  | *Reserved.* Its lines |
| `client[].file` | string | yes | *Reserved.* Its file |
| `client[].label` | string, or `null` |  | *Reserved.* A title for it |
| `client[].name` | string | yes | *Reserved.* The track's name |
| `client[].redacted_fields` | u64 |  | *Reserved.* How many secret values were left out |
| `device_state` | object, or `null` |  | *Reserved.* The hinge, posture and screen over time |
| `device_state.count` | u64 |  | *Reserved.* Its lines |
| `device_state.file` | string | yes | *Reserved.* Its file |
| `device_state.source` | string |  | *Reserved.* What the device was read with |
| `events` | object, or `null` |  | Calls, input and markers |
| `events.count` | u64 |  | Its lines |
| `events.file` | string | yes | Its file |
| `logs` | list of objects |  | The device's logs, one entry a source |
| `logs[].clock` | string |  | The clock `src_t` is on |
| `logs[].count` | u64 |  | Its lines |
| `logs[].file` | string | yes | Its file |
| `logs[].source` | string | yes | `logcat` or `unified-log` |
| `network` | object, or `null` |  | Network flows |
| `network.bodies` | bool |  | *Reserved.* Always `false`: no body is kept |
| `network.count` | u64 |  | Its lines |
| `network.dropped` | u64 |  | Flows that never reached the recording |
| `network.file` | string | yes | Its file |
| `network.kind` | string, or `null` |  | `inspect`: requests, decrypted. `proxy`: connections by host |
| `perf` | object, or `null` |  | Performance samples |
| `perf.file` | string | yes | Its file |
| `perf.metrics` | list of strings |  | The metrics in it; empty when they aren't known |

### `video`

| Field | Type | Required | What it is |
|---|---|---|---|
| `bitrate_min_bps` | u64, or `null` |  | *Reserved.* Always `null` |
| `bytes` | u64 |  | The video's size |
| `codec` | string | yes | `h264` in segments, `vp9` in a WebM |
| `file` | string, or `null` |  | The WebM, once there is one |
| `fps_max` | u32 |  | The most frames a second |
| `height` | u32 |  | The first picture's size, pixels |
| `keyframe_interval_ms` | u32 |  | How often the live H.264 encoder was asked for a keyframe. It says nothing of the WebM |
| `max_size` | u32 |  | Its longest side |
| `max_size_requested` | u32 |  | The longest side that was asked for |
| `offset_ns` | u64 |  | The first frame's `t` |
| `pictures` | list of objects |  | *Reserved.* The picture's size and screen over time, each until the next |
| `pictures[].display` | string, or `null` |  | *Reserved.* Which of `device.displays` it shows |
| `pictures[].height` | u32 | yes | *Reserved.* Its size in the segments |
| `pictures[].rect` | object, or `null` |  | *Reserved.* Where it lies in the WebM's frame |
| `pictures[].rect.height` | u32 | yes | *Reserved.* Pixels |
| `pictures[].rect.width` | u32 | yes | *Reserved.* Pixels |
| `pictures[].rect.x` | u32 | yes | *Reserved.* Pixels from the left |
| `pictures[].rect.y` | u32 | yes | *Reserved.* Pixels from the top |
| `pictures[].t_ns` | u64 | yes | *Reserved.* From when |
| `pictures[].width` | u32 | yes | *Reserved.* Its size in the segments |
| `shared_encoder` | bool |  | A live stream used the same encoder |
| `state` | `segments`, `transcoding`, `webm`, `failed` | yes | Which form it has: see "Which video to play" |
| `tfdt_base_ns` | u64 |  | What to take off a segment's own times to get `t` |
| `transcode` | object, or `null` |  | What made, or will make, the WebM |
| `transcode.preset` | string |  | `size`, `fast` or `off` |
| `transcode.seconds` | f64 |  | How long it took |
| `transcode.tool` | string |  | The program, once it ran |
| `width` | u32 |  | The first picture's size, pixels |
<!-- /generated -->

simee also writes these, which its types don't name: `video.backend` (`stock` when the platform's own tool made the video)
and `attachments[].source` (`signposts` when the capture holds the app's signposts).

### `state`

A recording whose `state` is `recording` or `finalizing` is still being made, or was when its recorder died. One that is
`partial` was cut off, and simee has said so. Read a `partial` one as far as it goes:

- The last line of any `.jsonl` file may be cut short. Skip a last line that isn't JSON.
- The counts in the manifest may be 0. Count the lines.
- A segment without a line in `index.jsonl` may be cut short. Leave it out.
- An `.idx` may be missing, short or have a cut last entry.

## The video

### Which video to play

`video.state` says it. A recording can be in any of these states for good, for instance when there is no ffmpeg:

| `video.state` | Play | What else to know |
|---|---|---|
| `segments` | `video/` | Not transcoded yet, or never will be (`transcode_off`) |
| `transcoding` | `video/` | A transcode runs, or was cut off. A `video.webm.part` isn't a video |
| `webm` | `video.file` | `video/` and `audio/` may still be there for a moment, or after a crash. They have the same frames |
| `failed` | `video/` | `warnings` has `transcode_failed:<why>` |

When the file the state names isn't there, try the other form. Without `video` in the manifest there is no video: nothing
was on the screen before the recording ended.

### Segments

Fragmented MP4 with H.264, a `moof` and an `mdat` in each segment. Each starts with a keyframe and is about 2 s long.
`video/index.jsonl` has a line for each, in order:

| Field | Type | What it is |
|---|---|---|
| `seq` | u64 | The segment `seg-<seq, six digits>.m4s` |
| `t_ns`, `end_ns` | u64 | Its start, and where the next would start |
| `bytes` | u64 | The file's size |
| `idr_t_ns` | list of u64 | Its keyframes' times |
| `samples` | u64 | Its frames |
| `init` | string, may be absent | The init segment from here on. `init.mp4` before the first that has it |

- **A frame's time** is its time in the file (`tfdt`, and the durations before it in `trun`) less `video.tfdt_base_ns`.
  In a recording that was started, that base is 0. In one saved from the ring (`origin.kind` `ring_save`) the segments
  keep the ring's times, so it is large.
- **Times are cut down to ticks** of the file's timescale, 90 kHz: up to 12 µs before the frame's true time.
- **When `init` changes, the decoder has to be set up again.** Get the picture's size from the SPS. The width and height
  boxes (`avc1`, `tkhd`) of a later init segment still say the first picture's size.

### WebM

VP9, and Opus when there is sound. The picture's size is the file's.

- **A frame's time** is its time in the file plus `video.offset_ns`: the file starts at the first frame, which comes a
  little after the recording's start.
- **Times are rounded to a millisecond**, so a frame can be up to 0.5 ms before or after its time in a track or in
  `video.pictures`. Compare with that much room, or the wrong picture shows for a frame.
- **Keyframes are up to 60 frames apart**, which is 2 s at 30 frames a second and longer when the screen was still.
  `video.keyframe_interval_ms` is the segments' and says nothing here. Seek with the file's Cues.
- **Frames come when the screen changes**, so the time between two varies. Hold a frame until the next.
- When the picture's size changed, a smaller or larger picture is fitted into the first one's size, centered on black.
  Once `video.pictures` is written, its `rect` says where the picture lies; without it the whole frame is the picture.

## The sound

`audio.state` says where it is: `webm` in the WebM's Opus track, `segments` in `audio/`. In a recording that still has
both forms of the video, the same rule holds.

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
| `src_t` | i64, or `null` |  | The source's own stamp, on the manifest's `clock` for it |
| `t` | i64 | yes | When it was logged |
| `tag` | string | yes | The tag, or the subsystem and category |

### `network/flows.jsonl`

| Field | Type | Required | What it is |
|---|---|---|---|
| `bytes_in` | u64 |  | Bytes the device received |
| `bytes_out` | u64 |  | Bytes it sent |
| `end` | i64 |  | When it ended |
| `headers` | map of strings |  | The request's headers |
| `http_version` | string, or `null` |  | The HTTP version |
| `method` | string | yes | The HTTP method |
| `status` | u16, or `null` |  | The status; absent without an answer |
| `t` | i64 | yes | When it began |
| `ttfb_ms` | f64, or `null` |  | Milliseconds to the first byte of the answer |
| `url` | string | yes | The URL, or a tunnel's `host:port` |

### `perf/samples.jsonl`

| Field | Type | Required | What it is |
|---|---|---|---|
| `m` | string | yes | The metric |
| `t` | i64 | yes | When |
| `v` | f64 | yes | Its value |
<!-- /generated -->

A line of `network/flows.jsonl` may also have:

- `seq`: the flow's number. A WebSocket has two lines with the same `seq` and `t`: one when it opens, one when it closes,
  which has `closed: true` and the whole socket's bytes. Keep the closed one.
- `clipped: true`: it began before the recording, and `t` is 0.

### The index files

`events.idx` is for `events.jsonl`, and so on. An entry is 16 bytes: `t` as a signed 64-bit integer and the byte offset of
a line as an unsigned one, both little-endian. There is one for the first line and then at least one every 256 lines or
1 s, each with the largest `t` so far. To read from a time, take the last entry before it and read on from its offset.

An index is only a shortcut: reading the track from its start gives the same lines. Do that when it is missing, when its
size isn't a multiple of 16, or when an offset lies past the end of the track.

## What a reader must do with what it doesn't know

A newer simee may add to version 1. A reader of version 1 keeps working if it does this:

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

A word of an enum (the fields whose type is a list of words) is only added with a new `schema_version`, and so is any
change that would make a version 1 reader fail or misread: a field taken away, given another type or meaning, or a new
required one. A test holds simee to that with `format-v1.json`.

simee itself reads a recording of its own version or an older one, and leaves a newer one untouched.

## The bundle

`recording_export {format: "bundle"}` writes a tar file (ustar) with the recording under `<id>/`. It is a recording as
described here, with these differences:

- In `events.jsonl`, `logs/` and `network/flows.jsonl`, typed text, tokens, passwords, cookies and secret URL parameters
  are replaced, and `redaction` says so: `state` `redacted`, the version of the `rules`, the `tracks`, and in `omitted`
  what was left out. With `reveal: true` nothing is replaced and `state` stays `raw`.
- Home folders are `~`.
- Attachments are left out, unless `reveal: true`.
- There are no `.idx` files.
- `audio/` is left out, though `audio` in the manifest still says `segments`. A WebM has its sound in it.
- When the recording has both forms of the video, only the WebM is in it.
- Only the four tracks above are in it. A track in a reserved field is named in `redaction.omitted`; one that simee
  doesn't know is still in the manifest, without its file.
- A range or a very long track leaves lines out, and `count` is what the bundle holds. That lines were cut, and that the
  video isn't redacted, is in the `warnings` of the export's answer, not in the bundle.
