# Demo clips

A demo clip is one file that describes a 5 to 15 s, self-contained, reproducible video of one
simee feature (#3605). This page is the format, the catalog command and `demo_render` for a clip that
needs no device. Live takes and replay are not built yet and are tracked on the same issue.

Clips live at `demos/<area>/<feature>.yaml`. The parser and every rule below are
`sim_core::demo`, tested on Linux; `demo_list` reads the files.

```bash
simee demo list                  # every clip: feature, duration, needs; invalid ones with their error
simee demo list --json           # the method's answer
```

`simee demo list` reads `demos/` in the current directory (`--dir`, `--benchmarks` name others; the method takes a relative path from the server's directory). Symbolic links are skipped, and a file that can't be read is listed as invalid. It exits non-zero when a clip fails a check, so CI can run it.

## The format

```yaml
feature: net/shaping            # <area>/<feature>: the file's place under demos/
title: Shaping the network of a simulator
caption: Slow the link, then watch the requests stretch in the Network pane.
duration_s: 12                  # 5 to 15
setup:
  devices:
    - {id: phone, platform: ios, form_factor: phone, os: "27.2", profile: iphone, fixture: "net:fixtures/shaper"}
  layout: network               # the desktop layout
  environment: studio           # the 3D environment
  state: {}                     # the starting state, handed to the setup
steps:                          # in time order
  - {at_s: 1.0, target: device, device: phone, action: network_shape, with: {preset: 3g}}
  - {at_s: 6.0, target: window, action: select_pane, with: {pane: Network}}
camera:
  rig: follow                   # a default rig or preset
  moments:                      # what a stitcher can match on
    - {at_s: 6.2, name: money shot, target: Network pane}
cut_points: {in_s: 0.5, out_s: 11.5}   # clean in and out frames for transitions
needs: [macos, ios-simulator]
```

Unknown keys are errors. A YAML error names its line and column.

| Field | Rule |
| --- | --- |
| `feature` | `<area>/<feature>`, lowercase letters, digits, `_` and `-`, equal to the file's path under `demos/`. |
| `duration_s` | Between 5 and 15. |
| `caption`, `benchmark` | A caption with a number names its row: `benchmark` is the text of the row's first cell (`Frame pacing` for `[Frame pacing](#frame-pacing)`), which must be one row, and every number in the caption is in that row's measurement cells (not its label, date or reproduce command). Prose outside a table names nothing. Digits after a letter (`h264`, `x86_64`) are part of a name. A caption with a number no row holds fails: measure it there first. |
| `setup.devices[].fixture` | `<area>:fixtures` or `<area>:fixtures/<app>`, with the clip's own area. A clip never uses a user's AVD or simulator, and a device with no fixture is an error. |
| `steps[]` | `at_s` inside the clip, in order; `target` is `window`, `device` or `scene`; a device step names a `device` listed in `setup.devices` (optional when there is exactly one). |
| `camera.moments[]`, `cut_points` | Inside the clip; `in_s` before `out_s`. |
| `needs` | What the host must have: `macos`, `ios-simulator`, `android-emulator`. An iOS device needs `macos` and `ios-simulator`, an Android one `android-emulator`; the list is exactly what the devices need. A clip with no device is synthetic: `needs` is empty, `[synthetic]` (alone) or `[macos]`. |

## Rendering

```bash
simee demo render demos/scene/spin.yaml --out spin.mp4 [--quality draft|final] [--dry-run]
```

`demo_render` (a task over MCP) draws a clip that needs no device on the software scene renderer
(`scene_record`'s, `docs/research/3d-capture.md`), from the default scene, with no window, GPU or
device, and writes an H.264 MP4 of exactly `duration_s`. `final` is 1280x720 at 30 fps (the
default), `draft` 320x180 at 15 fps; a clip of `duration_s` D has `D * fps + 1` frames. The same
clip and quality write the same bytes. A clip whose `needs` name a device or `macos` is refused,
naming them. On Linux and Windows the MP4 needs a build with the `openh264` feature.

A `scene` step's `action` is a change a `scene_play` step makes (`yaw`, `spin`, `focus`, `flip`,
`zoom`, `view`, ...); its `with` gives `duration_ms` and `ease`, and the change's value as `value`
(`degrees` for `yaw` and `spin`; a `spin` is in-plane and turns in quarters, so its degrees must be a multiple of 90; `target` for `focus`, default `screen`; `flip` and `reset` default to true).
Window steps and the camera rig are not drawn yet.

## Rendering off macOS

A take is the desktop's headless `--scene-script` run with `--video` (`desktop/src/video_sink.rs`):
it draws the 3D scene on the host's GPU, or on a CPU adapter (Mesa's lavapipe, WARP), and encodes
H.264 in process with OpenH264 (Linux needs the desktop's `openh264` feature). A take never steps
the scene down for a CPU adapter: it renders at its scripted detail and quality
(`SIMEE_SCENE_TAKE=1` makes any other run one; `docs/desktop.md`).

`.github/workflows/demo-render.yml` renders `scripts/media/demo-render-clip.json` (a yaw and a
pause, 11 frames at 10 fps, 480x360 points) on `ubuntu-latest` (lavapipe) and `windows-latest`
(WARP) when a file that affects rendering changes. `scripts/media/check-clip.py` checks each clip
with ffprobe (H.264, yuv420p, the frame count) and one pinned frame: frame 5 shrunk to 8x8 and
compared with `scripts/media/pins/demo-render-<host>.json` within a tolerance, since the two
software rasterizers don't agree to the pixel. A pin holds for that host family only. To re-pin
after a rendering change, run the job: a mismatch prints this run's values; or write one with
`check-clip.py --write-pin FILE`. ffmpeg is the pinned BtbN build `scripts/ci/ffmpeg-fetch.sh`
fetches on Linux; Windows uses gyan.dev's versioned 9.1 release (a release tag that isn't deleted), both checked against a SHA-256. The pin's tolerance is a mean difference of 10 and a largest of 48 (of 255) over the 8x8 frame's 192 values.

HEVC Main 10 has no encoder off macOS yet: the host refuses it and names the encoder it lacks
(`crates/sim-encode/src/offline.rs`).

## Action checks

The catalog checks each step's `action`: a `device` step names a method of the API's table
(`simee help`), a `scene` step a `scene_play` change. A `window` step's verb belongs to the desktop
and has no table to check against yet, so it is not checked.

## Render-speed quality gate

A faster render only counts if it looks the same (#3847). `scripts/media/quality-gate.sh` compares a
new render with the previous master and prints per-stage times as a Markdown table, to
`$GITHUB_STEP_SUMMARY` when set, else to `--summary FILE`, and always to stdout.

```bash
scripts/media/quality-gate.sh master.mp4 new.mp4                  # frames must be identical
scripts/media/quality-gate.sh --mode encoder master.mp4 new.mp4   # the encoder changed
```

- `identical` (the default) decodes both videos with `ffmpeg -f framemd5` and fails on a different
  frame count or any frame whose MD5 differs, naming how many differ and the first index. Use it for
  changes that must not alter a pixel: parallel clips, a cached build, skipped duplicate frames.
- `encoder` is for changed encoder settings: the candidate's SSIM against the reference must be at
  least 0.995 (`--ssim-floor`), and its VMAF at least 98 (`--vmaf-floor`) where ffmpeg has `libvmaf`.
  Without it the summary says VMAF was skipped, never passed. Both videos must be the same size.

Exit status is 0 on a pass, 1 when the gate fails, 2 for a usage error or no ffmpeg.
`scripts/test-quality-gate.sh` tests it (and skips when ffmpeg is missing). The gate times its own
stages only; per-stage times for the build, render, encode and upload, the baseline and the target
total are not recorded yet, and the gate is not wired into CI.

## Not built yet

- An Android-replay clip rendered off macOS (it needs a recording made on a device lane), `needs`
  routing of Android and synthetic clips to Linux workers (#3658), render seconds per output second
  on lavapipe, WARP and a Mac GPU, and an HEVC Main 10 encoder off macOS (Media Foundation, VA-API
  or ffmpeg).

- Live takes and replay from a take cached by the hash of the clip's setup and steps, so a clip
  that needs a device or macOS can't render yet; `--camera` presets and the camera rig (#3601).
- The window script's vocabulary.
