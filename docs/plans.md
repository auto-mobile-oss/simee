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

Not yet: a step naming a plan `device` label (a plan runs on the one device the call names),
`lookFor` in a swipe or scroll, and `{session}` (#2465).
