# Running plans on a device

`plan_run`, `plan_status` and `plan_cancel` (#3339) run an AutoMobile plan on one device through
`sim-plan`'s executor. Every step is a call to the same method table a client uses, so the device
lease (`device_lease`) and the call trace apply to a step unchanged; `owner` goes with each call.

```
simee plan-run <device> plan.yaml --param name=value
simee plan-status <run>
simee plan-cancel <run>
```

- `plan` is a plan file's absolute path or the YAML itself. `screenshots` is `on_failure` (the
  default: a failed step saves an `observe` frame) or `never`.
- A step that names an element (`tapOn`, `waitFor`, a swipe's container) is resolved against a fresh
  `observe`: exact `text`, `textAny`, `id` or `contentDescription`, then the center of the node. A
  selector that matches nothing fails the step and names itself.
- `plan_run` blocks until the run ends (MCP runs it as a task). Give it a `run` name (lowercase
  letters, digits, `_`) and another connection can `plan_cancel` it: the step in progress finishes,
  then the run ends `canceled`. A `waitFor` in progress stops polling at once. A run started by
  another process (the CLI) is reached through a `cancel` file beside its `record.json`.
- The record is kept in memory (the last 64 runs of a process) and in
  `<state dir>/broker/plans/<run>/record.json`, with each failure capture beside it
  (`step-<n>.capture.json`). A record file whose process is gone reads as `interrupted` and is never
  resumed. Each step's duration is the perf series `plan.<run>.step_ms`.
- `criticalSection` (#3536) is mapped and run by `sim-plan`'s runner, which splits a plan into one
  track per device: the devices that reach a section with the same `lock` wait at a barrier of
  `deviceCount` (or fail at its `timeout`, 30 s by default), then each runs the section's `steps`
  holding the lock, one at a time in arrival order. The tracks take turns on one thread, so a
  section never overlaps another and the plan's step order is kept where nothing waits. A step
  that fails inside a section lets the lock go and ends that device's track; the other tracks go on
  and the run ends `failed`. A section is not retried. The record's `section` has `wait_ms` and
  `hold_ms`. Until `plan_run` drives more than one device (below), a section with a `deviceCount`
  above 1 times out there.

## A folder of plans, for CI (#4118)

`plan_suite` runs every plan in a directory on one device, in the order of their paths, and answers
one report. `plan_list` names what it would run. Over the CLI, `plan-run` given a directory is the
suite:

```
simee plan-list plans/ --recursive
simee plan-run emulator-5554 plans/ --recursive --filter smoke --report plan-report.jsonl
```

- `.yaml` and `.yml` files count; a name starting with `_` or `.` is a fragment for `include:` and
  is left out. `recursive` reads the subdirectories; `filter` keeps the paths containing its text.
  A directory with no plan, or none matching, is refused: an empty suite is not a pass.
- Each plan is a `plan_run` named `<suite>_<nnn>` (`suite` names it), so its record and failure
  captures are where `plan_status` reads them. `params` and `screenshots` go to every plan.
- A failing plan doesn't stop the rest; `fail_fast` stops at the first one and the others are
  `not_run`. A plan that can't be read or mapped is an `error`; a canceled plan stops the suite.
- Each result has the plan's path, `name`, `status` (`passed`, `skipped`, `failed`, `canceled`,
  `interrupted`, `error`, `not_run`), `duration_ms` and `record` (the path of its `record.json`).
- The report is the call's answer, and is kept as `report.json` and `report.jsonl` (a line per plan
  and a last `summary` line) under `<state dir>/broker/plan-suites/<suite>/`; `--report <file>`
  writes the lines where CI keeps its artifacts.
- The exit code is 0 when every plan passed or was skipped (a plan whose `requires:` the device
  doesn't meet), 1 when any plan failed, errored, was canceled or was left out. Stderr has the
  command that reruns each plan that didn't pass, with its `secretParameters` left out.

A CI job (a macOS runner with an emulator or simulator booted):

```yaml
- name: Run the plans
  run: simee plan-run "$DEVICE" plans/ --recursive --report plan-report.jsonl
- name: Keep the report
  if: always()
  uses: actions/upload-artifact@v4
  with:
    name: plan-report
    path: plan-report.jsonl
```

A failure prints, for example, `rerun: simee plan-run emulator-5554 /work/plans/login.yaml`, to
paste on a laptop. Not yet: plans running in parallel on several devices.

## Conditions, included plans and requirements (#4117)

Three keys let one plan cover a phone and a tablet and keep its login steps in one place. `sim-plan`
reads them; `plan_run` fills in the device's facts from the `devices` list.

**`when:`** on a step runs it only when every key it names holds. `platform` (`android`, `ios`,
`tvos`, `visionos`, `watchos`) and `formFactor` (`phone`, `tablet`, `foldable`, `watch`, `tv`,
`auto`, `vision`) take a name or a list and match the device the run drives. `contains` and
`notContains` are `expect`'s literal checks, read against the output of the step that ran before on
that device. A `when:` with `steps:` and no `tool` is a group: each nested step takes its condition
(groups nest, each condition has to hold). A step under a false condition sends no call and is
recorded `skipped` with a `skip_reason`; a fact the run doesn't know counts as false.

```yaml
steps:
  - tool: launchApp
    appId: com.example.app
  - when: { platform: ios, formFactor: [tablet, foldable] }
    steps:
      - tool: tapOn
        text: Sidebar
      - tool: tapOn
        text: Inbox
  - tool: tapOn
    text: Dismiss
    when: { contains: Welcome back }
```

**`include:`** puts another plan's steps in place of the step. The path is relative to the including
plan's directory, `params` fill the `${name}` placeholders of the included steps (a name it doesn't
give stays for the run's own parameters), and a `when:` on the include guards everything it brings.
The included plan's `secretParameters` join the including plan's. An included step may name a
`device` only if the including plan declares it. Each step of the record says which file it came from
(`source`).

```yaml
steps:
  - include: flows/login.yaml
    params: { user: ada }
```

Reading is confined to the plan's directory: with `plan_run`, `plan` must be a file path, and its
includes are read from its directory and below. An absolute path, a `..` that climbs out of the root
and a symlink whose target is outside it are refused, as is a cycle (the error shows the chain,
`a.yaml -> b.yaml -> a.yaml`), a file over 1 MiB and more than 8 levels of includes. Inline YAML has
no directory, so it can't include. In code, `Plan::load(root, file)` reads a plan with its includes
and `Plan::expand_includes` takes any `Loader`; `Plan::map` on an unexpanded plan names the
`include` step it can't map.

**`requires:`** says what the device must be, in `session_open`'s requirement model (`platform`,
`form_factor`, `sub_platform`, `hardware`, `os`; `formFactor` and `subPlatform` are accepted too).
A device that doesn't satisfy it gets a run that ends `skipped`, with no steps and the reason in
`error`, not a failure. In an included plan it skips only the steps that plan brought.

```yaml
name: tablet-only
requires:
  platform: android
  form_factor: tablet
  os: { minimum: "14" }
steps:
  - tool: tapOn
    text: Sidebar
```

`plan_run` knows a device's platform, form factor, device type and OS release from the device list;
a requirement or condition that names a fact the list lacks is not met. `criticalSection` steps take
`when:` themselves (a skipped section is recorded `skipped` and doesn't join its barrier), but a
group can't hold one.

Not yet: a step naming a plan `device` label (a plan runs on the one device the call names),
`lookFor` in a swipe or scroll, and `{session}` (#2465).
