# Demo clips

A demo clip is one file that describes a 5 to 15 s, self-contained, reproducible video of one
simee feature (#3605). This page is the format and the catalog command. Rendering a clip
(`demo_render`, live takes and replay) is not built yet and is tracked on the same issue.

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

- `demo_render` (`simee demo render <clip> --out out.mp4 [--camera preset] [--quality draft|final]`),
  with live takes and replay from a take cached by the hash of the clip's setup and steps.
- The step vocabulary beyond what `scene_play`, the desktop's window script and the device API
  already name: the validator checks a step's shape and timing, not that its `action` exists.
