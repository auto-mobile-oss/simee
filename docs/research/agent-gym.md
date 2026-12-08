# simee as a gym for mobile GUI agents

Research and design, 2026-12-08. Nothing here is built. This document asks whether simee can be
the environment that mobile GUI agents are evaluated and trained in, on Android and iOS, and what
it would take. Statements about simee cite the file or issue they come from. Statements about
other projects link their source. No simee number appears here that `docs/benchmarks.md` does not
hold. Anything else is listed under [What to measure](#what-to-measure) as not yet measured.

## The problem and who it serves

A GUI agent benchmark is a set of tasks ("send Alice the text 'running late'"), a device in a known
starting state, an agent that sees the screen and acts on it, and a checker that decides whether
the task succeeded. Training uses the same loop thousands of times, with the checker as the reward.
The environment's cost is paid per episode: put the device in its starting state, run the steps,
check the result, then put the device back. Evaluation can tolerate minutes per task. Reinforcement
learning and large evaluation sweeps cannot.

Who this serves:

- **Agent and model researchers** who run AndroidWorld-style suites today and want shorter
  wall-clock runs, more devices per host, and a working setup on Apple silicon.
- **Teams training agents with RL** for whom reset latency and devices per host set the number of
  episodes per hour.
- **App teams** who want to know whether an agent can use *their* app on both platforms, with
  their app's data as the success signal.
- **AutoMobile**, simee's main client (`docs/design/session-broker.md`), whose plans, sessions and
  pools a gym runner would reuse rather than duplicate.

## What existing gyms do

| Gym | Platform, scale | Reset | Success check | Parallelism |
| --- | --- | --- | --- | --- |
| [AndroidWorld](https://github.com/google-research/android_world) ([paper](https://arxiv.org/html/2405.14573)) | Android 13 (Pixel 6, API 33), 116 tasks, 20 apps, parameterized | Per-task `initialize_task` and `tear_down` over adb (the SMS task clears the message database on both), device clock set to a fixed time; the emulator runs with `-no-snapshot` | `is_successful` reads system state over adb: app SQLite databases (rows added or deleted), files, settings; UI elements only where state isn't reachable | Not described in the README beyond an experimental Docker image |
| [AndroidEnv](https://github.com/google-deepmind/android_env) | The RL interface AndroidWorld 1.x builds on (`android_env==1.2.3`) | `load_state` via the emulator's gRPC `SnapshotService.LoadSnapshot` when a snapshot name is configured (`emulator_simulator.py` at v1.2.3) | Task-defined | One emulator per environment |
| [MobileWorld](https://arxiv.org/html/2512.19432v3) (ACL 2026) | Android, 201 tasks, 20 apps; 22.4% agent-user tasks, 19.9% MCP tasks | AVD snapshots per task; self-hosted backends (Mattermost, Mastodon) restored from a snapshot of their PostgreSQL data, then the Compose stack relaunched; all inside Docker-in-Docker | Backend database queries (47.3%), local storage over adb (36.8%), answer matching (10.9%), app callbacks (5.0%) | Not reported |
| [AndroidLab](https://arxiv.org/html/2410.24024v2) | Android, 138 tasks, 9 apps; AVD on arm64 Mac or Docker on x86_64 Linux | AVD reset between evaluations | Per-task checks | Not detailed |
| [B-MoCA](https://arxiv.org/html/2404.16660v2) | Android, 131 tasks, randomized device configurations | Not detailed | Rule-based success detectors | Not detailed |
| [iOSWorld](https://github.com/ljang0/iOSWorld) ([paper](https://arxiv.org/html/2606.09764v1)) | iOS 26 simulator, 133 tasks, 26 purpose-built SwiftUI apps | Workers start from cloned simulators of a source device (`run_parallel.sh --source-udid`) | Rubric criteria scored by an LLM judge over the trajectory | `--workers 4` in its example |
| [OSWorld](https://github.com/xlang-ai/OSWorld) (desktop analogue) | Ubuntu and Windows VMs | Per-task VM snapshot revert, then setup scripts | Scripts that inspect final desktop state | `run_multienv.py --num_envs 10` on Docker (needs KVM) or AWS |

The field moves fast. AndroidWorld's original best agent scored 30.6%
([paper](https://arxiv.org/html/2405.14573)); aggregators now list scores of 86.2% and one
unverified 97.4% ([benchmarklist](https://benchmarklist.com/benchmarks/androidworld/)). MobileWorld
was built because AndroidWorld is close to saturated, and its best framework reaches 51.7%.
Saturation pushes benchmarks toward longer, multi-app, backend-backed tasks (MobileWorld averages
27.8 steps per task against AndroidWorld's 14.3), which makes per-episode cost and reset fidelity
matter more.

## Where they hurt

- **Reset is slow or partial.** AndroidWorld resets with per-task adb code and runs the emulator
  with `-no-snapshot`. Anything a task's teardown forgets leaks into the next task. Its M3A agent
  averages 3.9 minutes per task ([paper](https://arxiv.org/html/2405.14573)). MobileWorld and
  AndroidEnv restore whole-VM snapshots, which is faithful but ties them to the stock emulator's
  snapshot service. OSWorld's README warns that interrupted runs leave containers behind.
- **Density.** AndroidWorld asks for 2 GB of memory and 8 GB of disk per emulator (README). On
  Apple silicon, its README lists known issues with the `emulator` package and suggests amd64
  images, which run slowly. Docker-based gyms need KVM, which macOS hosts lack (OSWorld README).
- **Android only.** The iOSWorld paper says interactive phone-agent benchmarks target Android, not
  native iOS. iOSWorld is the first exception, and it runs four cloned simulators driven by scripts.
- **Flaky or soft success checks.** AndroidWorld notes that actions are asynchronous and adds
  `wait_to_stabilize` so `get_state` does not read a transient UI. LLM-judged rubrics (iOSWorld)
  are cheaper to write but are not deterministic. State-based checks (AndroidWorld, MobileWorld's
  database queries) are the most reliable, and they need a way into app data.

## What simee already has

| Need | simee today | Where |
| --- | --- | --- |
| Screenshots | `screenshot`: 20.1 ms on Android via `simee serve` against 562.7 ms for `adb exec-out screencap`; 36 ms on iOS against 601 ms for `simctl io screenshot` | `docs/benchmarks.md` |
| Accessibility tree with diffs | `observe`, `watch` (cursor long poll, v1 frames with node keys and hashes), `observe_stop` | `docs/observe.md`, `crates/sim-core/src/a11y/wire.rs` |
| Actions | `tap`, `swipe`, `type`, `key`, `button`, `act`, `global_action`, `hit_test`; iOS `tap` 12.6 ms, `type` of 20 characters 121 ms | `docs/mcp.md`, `docs/observe.md` "Actions", `docs/benchmarks.md` "iOS input defaults" |
| App data reads | `db_query` (SQLite through the platform's `sqlite3 -json`; Android needs a debuggable build on API 34+ via `run-as`), `prefs_read`, `containers`, `ls`, `read` | `crates/sim-api/src/methods.rs`, `docs/mcp.md` |
| Logs and network | `logs`, `network_flows`, `network_har`, `network_mock` | `docs/mcp.md` |
| Per-app state transfer | `app_export`, `app_import` (binary, data, prefs; Android via `run-as` or root) | `docs/api.md` |
| Whole-device templates | iOS `golden_ensure` and `clone` (APFS clones, about 4 s per clone, 10-30 MB of volume space each); Android golden userdata per system image (#226) and `clone`; `erase` re-clones Android user data from the golden | `docs/farm.md`, `docs/farm-android.md`, `docs/api.md` |
| Many devices | `boot_many` with concurrency K, host admission (`admission_check`, `farm_ceiling`), `park`/`unpark` | `docs/farm.md`, `crates/sim-host` |
| Agent front end | MCP server over the method table, toolsets, confirmations, audit log | `docs/mcp.md`, `docs/mcp-safety.md` |
| A task format and a scorer (device-free) | MCP evals: JSON tasks with `goal`, `world`, reference `plan`, `end` state, run in CI against a fake backend | `docs/mcp-evals.md`, `crates/sim-mcp/tests/evals/` |
| Trajectory capture | Recording design: video, input, events, logs and network on one clock | `docs/design/record-playback.md` (#1031) |

What is designed but not built: the session broker with leases (#2461), the mutation journal
(#2462), `reset` (#2464), sessions (#2465), pools (#2466) and `plan_run` (#2467, #2468), all in
`docs/design/session-broker.md`; `device_snapshot` for app data plus settings (#2511); Android VM
snapshots (#173, blocked on the renderer's `stream_renderer_snapshot`, `docs/roadmap-android.md`);
iOS golden clones in the farm path (#1100).

## Design

The gym is a thin layer over the broker. It adds a task format, a checker vocabulary, an episode
runner and an adapter. Every device action stays an API method, per AGENTS.md's rule that the CLI
and MCP are fronts over `sim-api`'s method table.

### Task definition

A task is a YAML file parsed by a pure `sim_core::gym::task` module (unit-tested on every host, as
AGENTS.md asks for pure logic). It extends the MCP evals task (`docs/mcp-evals.md`) from a fake
world to a real device:

```yaml
id: sms_send_message
platforms: [android, ios]           # a task names each platform it supports
requirements: {platform: android, api: 36, form_factor: phone}   # the broker's requirement model
params:                              # generated from a seed, AndroidWorld-style
  contact: {kind: person_name}
  body: {kind: sentence, words: [3, 8]}
goal: "Send {contact} the message '{body}'."
fixture:                             # how the starting state is made (next section)
  base: golden                       # golden | snapshot:<name> | current
  apps: [bundles/messages.simee-app] # app_import bundles
  steps:                             # plan steps (#2467's format): method calls, no agent
    - {method: launch, bundle_id: com.example.messages, restart: true}
budget: {steps: 30, seconds: 300}
success:                             # every check must pass; partial credit = passed / total
  - db: {bundle_id: com.example.messages, path: databases/messages.db,
         sql: "select count(*) from msg where addr=? and body=?",
         params: ["{contact.phone}", "{body}"], expect: 1}
  - observe: {window_contains: {text: "{body}"}}   # optional UI corroboration
reset: journal                       # where the broker's reset ladder starts (#2464)
```

Setup steps reuse the plan format and `plan_run` (#2467, #2468), so the setup runs through the
dispatcher with the session's lease, journal and backend selection
(`docs/design/session-broker.md` "Plans"). Parameter generation is seeded and recorded in the
episode's result, so a failure can be replayed exactly.

### State setup and reset

Reset is the broker's reset ladder (`docs/design/session-broker.md` "Reset (#2464)"): `journal`,
then `clean_apps`, then `baseline`, then `destroy`. The gym picks where the ladder starts per task:

| Rung | What it restores | Android | iOS | Status |
| --- | --- | --- | --- | --- |
| Journal revert | Settings, locale, location, permissions, status bar and other setters the episode called | Prior values recorded per setter | Same | Designed, #2462 |
| App data | The apps the task touches | `app_import` of the task's bundle | Same | Built (`app_export`/`app_import`) |
| App data plus settings | The above plus secure/global/system settings or defaults domains | `device_snapshot_restore` | Same | Designed, #2511 |
| Whole disk | Everything on disk; RAM is not restored, so a cold boot follows | `erase` re-clones from the golden user data (#226), then boot | Re-clone from `golden_ensure`'s golden (#1100) | Built as methods; `reset {to: baseline}` is #2464 |
| Whole VM | RAM, vCPUs, devices and disk | VM snapshot load | No equivalent in CoreSimulator that simee uses | #173, blocked on the renderer |

The agent's own actions do not go through setters (a tap that changes a setting inside the Settings
app is not journaled), so the journal alone is not a clean reset for a GUI episode. The default for
a gym task is therefore **app-scoped reset**: revert the journal, then `app_import` the task's
bundles over the apps it names, then relaunch. That costs an import and an app start, not a boot.
Tasks that touch system apps or settings through the UI use `device_snapshot_restore` (#2511) once
it exists, or the whole-disk rung today.

After #173, Android tasks can start from a VM snapshot taken after setup. The episode then skips
setup entirely, which is how MobileWorld and AndroidEnv reset. `docs/farm-android.md` notes that
restoring RAM as a private mapping of a shared file would also share clean guest pages between
devices, which is a density gain no stock-emulator gym gets. iOS has no in-place equivalent in the
paths simee uses, so iOS resets stay at the app-data and clone rungs.

A reset is verified before the next episode starts: `settle` passes and the task's optional
`precondition` checks (the same vocabulary as `success`) hold. A failed precondition sends the
device down the ladder rather than letting a dirty start score as an agent failure.

### Success and reward checkers

Checkers are declarative and deterministic by default. Each one maps to an existing read-only
method, so a checker cannot change device state:

| Checker | Method | Notes |
| --- | --- | --- |
| `db` | `db_query` (with `snapshot: true` for a consistent copy) | Android requires a debuggable build on API 34+ or root (`docs/mcp.md`); release apps such as AndroidWorld's F-Droid builds need the root path (open question below) |
| `prefs` | `prefs_read` | SharedPreferences and iOS defaults |
| `file` | `ls`, `read` in `containers` | Downloads, exports, photos |
| `observe` | `observe` | Node text, content description, window, focus; keys are stable within a frame (`docs/observe.md` "Keys") |
| `foreground` | `apps` / `info` | Which app and activity is in front |
| `log` | `logs` | A line matching a pattern since the episode started |
| `network` | `network_flows` | A request the app made (method, host, path, body digest); needs inspection on (`docs/mcp.md`) |
| `answer` | none | The agent's final text against a regex or exact match, as MobileWorld's 10.9% |
| `judge` | none | An LLM rubric, allowed but reported in a separate column so it never mixes with deterministic scores |

The reward for training is the fraction of checks that pass, with the whole-task pass as the
evaluation metric. Checks run after the agent says it is done and after `settle` (Android) or
`wait_idle` (iOS), which addresses the transient-UI reads AndroidWorld guards against.

### Observation and action space

The gym exposes what the MCP server already serves, through one episode object:

- **Observations**: a screenshot (scaled per #200 for model input), the `observe` frame, and
  optionally the `watch` diff since the last step, so an agent that keeps a tree pays for changes
  only (`docs/observe.md` "Diffs").
- **Actions**: a fixed core set that maps to AndroidWorld's JSON actions (click, long press, scroll,
  input text, home, back, enter, open app, answer, wait), implemented with `tap`, `swipe`, `type`,
  `key`, `button`, `launch`; and node actions (`act`, `global_action`) for agents that act on the
  tree. MobileWorld-style tool-call tasks get the rest of the MCP tool list, filtered by toolset.
- **A step** is one action, then a settle wait with a bound, then the next observation. The step's
  timing is recorded so steps per second can be reported per phase.
- **Trajectories**: with recording on (`record_start`, `recording_events`, #1031), every episode
  leaves video, input and events on one clock, which is training data for imitation learning.

### Parallelism through the broker

A gym run is a set of episodes over a pool. The runner calls `pool_set` with the task suite's
requirements and `warm_min` equal to the number of workers (#2466), then for each episode
`session_open` (#2465), the episode, and `session_close` with the task's reset disposition. Leases
(#2461) make sure two workers never share a device, the host verdict (`crates/sim-host`) holds
boots when the host is saturated, and `max_uses` retires a device to `baseline` after a set number
of episodes so slow drift cannot accumulate. Receipts give per-phase timings for free
(`queue_ms`, `boot_ms`, `settle_ms`, `ready_ms`, `docs/design/session-broker.md` "Receipt"), so the
gym's reset latency is read from `broker_stats`, not instrumented separately.

### An AndroidWorld-compatible adapter

Existing agents should run unchanged. AndroidWorld's seam is the `AsyncEnv` class
(`android_world/env/interface.py`: `reset`, `get_state`, `execute_action`, `ask_question`,
`foreground_activity_name`, screen sizes), and its tasks are `TaskEval` subclasses whose
`initialize_task`, `is_successful` and `tear_down` call adb through the env's controller. Under it,
AndroidEnv 1.2.3 calls the emulator's gRPC `EmulatorController` (`getStatus`, `sendTouch`,
`sendKey`, `getScreenshot`, `setVmState`) and `SnapshotService` (`ListSnapshots`, `LoadSnapshot`).

Two adapters, both worth building:

1. **emu speaks enough of stock's gRPC.** emu already serves stock's gRPC service behind `-grpc`,
   with only `streamAudio` and `injectAudio` implemented and every other method answering
   UNIMPLEMENTED (`apps/emu/MAP.md` "grpc.rs"). Adding the five `EmulatorController` methods above
   lets AndroidWorld start against an emu AVD with its own launcher command unchanged, and emu
   already serves adb on `emulator-<port>`, so the tasks' adb checks run as written. AndroidWorld's
   accessibility forwarder app also uses the gRPC port (README); whether it needs a method emu lacks
   is an open question. `SnapshotService` waits for #173.
2. **A Python `SimeeEnv(AsyncEnv)`** over `simee serve`'s JSON-lines socket: `get_state` from
   `screenshot` and `observe` (mapped to AndroidWorld's `State` with `ui_elements`), actions from
   the API, `reset` from the broker. This is the path to iOS: the same agent code runs on an iOS
   device, with tasks that have an iOS check.

AndroidEnv's newer main branch replaces the emulator stub with an on-device WebSocket server
(`android_env/components/device_connection.py`); AndroidWorld pins 1.2.3, so adapter 1 targets
that.

### iOS as a differentiator

No Android gym runs iOS, and iOSWorld drives four cloned simulators with an LLM judge. simee drives
iOS devices with the same method table as Android: golden clones (`golden_ensure`, `boot_many
{clone_from, count}`), the slim profile that settled four clones in 43 s against 229 s before
(`docs/benchmarks.md`), the accessibility tree in the same v1 wire format (`docs/observe.md`,
`sim_core::a11y::ios_wire`), and app data reads (`db_query`, `prefs_read`, containers) that work
on any app without a debuggable build, since the host reads the simulator's containers directly.
That makes state-based checks easier on iOS than on Android. One task file with an Android check
and an iOS check gives a cross-platform score for the same goal, which no existing benchmark
reports.

## What to measure

Every number below is **not yet measured** for the gym. Rows that exist for the parts are cited;
the gym's own rows go in `docs/benchmarks.md` under the quiet-host protocol
(`docs/research/bench-protocol.md`) once a script exists.

| Measure | Definition | Today |
| --- | --- | --- |
| Reset latency, app-scoped | `session_close` with `journal` plus `app_import` of one bundle to the next episode's first observation | Not yet measured |
| Reset latency, whole disk | `erase` or re-clone, boot, settle | Not yet measured as one number; parts: Android warm boot 3.5 s, iOS clone about 4 s, iOS slim settle 20.1 s (`docs/benchmarks.md`, `docs/farm.md`) |
| Reset latency, VM snapshot | Load to first observation | Not yet possible (#173) |
| Steps per second | Action, settle, screenshot and `observe` per step, per device | Not yet measured; parts: Android screenshot 20.1 ms, iOS tap 12.6 ms (`docs/benchmarks.md`) |
| Devices per host | Settled devices a host keeps in admission with an agent stepping each | Not yet measured with a workload; idle farms: 8 Android settled in 266 s, 8 iOS slim in 392 s (`docs/benchmarks.md`) |
| Checker reliability | Same trajectory checked 20 times: disagreement rate | Not yet measured |
| AndroidWorld parity | Same agent, same seed, stock emulator against emu, task success per task | Not yet measured |

The comparison that matters to users is episodes per hour per host for one AndroidWorld agent on
the stock emulator against emu, same host and day, both warm, median of at least 3 runs.

## Risks and open questions

- **Release builds and app data.** `db_query` on Android reaches data through `run-as`, which needs
  a debuggable build (`docs/mcp.md`). AndroidWorld's apps are release builds; its checks use adb as
  root. Should the gym's `db` checker fall back to root reads on images with root, as `app_export`
  already does (`docs/api.md`)?
- **UI-driven state is not journaled.** Only API setters are journaled (#2462). How often does an
  app-scoped reset leave state behind in practice? The precondition check catches it; the leak rate
  needs measuring per suite.
- **Clock and randomness.** AndroidWorld fixes the device clock per task. simee has no device-time
  method listed in `docs/api.md` today; #2446 adds `clock {device, set|offset_s}` with both
  backends, and the gym needs it journaled (#2462) so a session's release restores the time.
- **Snapshot timing.** #173 is blocked on the renderer. Until it lands, Android resets that need
  more than app data cost a boot and a settle.
- **Licensing of task suites.** AndroidWorld's tasks are Apache-2.0; the gym should run them through
  the adapter rather than copy them.
- **gRPC surface.** Which stock gRPC methods, beyond the five AndroidEnv 1.2.3 calls, do
  AndroidWorld and its forwarder app use? Enumerate from source before committing to adapter 1.
- **Backends for self-hosted services.** MobileWorld's largest checker class queries backends it
  hosts. simee's `network_mock` can stand in for some; a real backend is outside simee's scope.

## Phased plan

1. **Adapter first.** Implement the gRPC methods AndroidEnv 1.2.3 needs in emu and run AndroidWorld
   unchanged against an emu AVD on Apple silicon. Measure parity and episodes per hour against the
   stock emulator.
2. **Task format and checkers.** `sim_core::gym` task parsing, parameter generation, and the checker
   vocabulary over existing read methods; a `gym_check` method; port ten AndroidWorld tasks as
   simee tasks with Android and iOS checks.
3. **Episodes on the broker.** Once #2461, #2462, #2464 to #2466 land: a `gym_run` task method that
   runs a suite over a pool with app-scoped resets, receipts as the timing source, and a
   `SimeeEnv(AsyncEnv)` adapter for iOS.
4. **Snapshot resets.** After #2511 and #173: per-task snapshots taken after setup, and the
   density measurement with shared guest pages.
5. **Training mode.** Recorded trajectories (#1031) and a step API with per-step rewards for RL
   frameworks.

## Proposed issues

1. **`emu: serve AndroidEnv's EmulatorController gRPC methods (getStatus, sendTouch, sendKey, getScreenshot, setVmState)`**
   emu's `-grpc` service answers UNIMPLEMENTED for everything but audio (`apps/emu/src/grpc.rs`).
   Implement the five methods AndroidEnv 1.2.3's `emulator_simulator.py` calls, so AndroidWorld runs
   unchanged against an emu AVD. Done when AndroidWorld's minimal task runner completes a task on emu,
   with a parity run against the stock emulator recorded. Depends on: none; `SnapshotService` follows
   #173.

2. **`sim-core: gym task format — parameters, fixtures, success checks, budgets`**
   A pure `sim_core::gym` module that parses task YAML (goal template, seeded parameters, fixture,
   budget, success and precondition checks, reset rung) with line and column errors, extending the
   MCP evals task shape (`docs/mcp-evals.md`). Fixture steps use the plan format. Depends on: #2467.

3. **`api: gym_check — evaluate a task's success checks against a device`**
   A read-only method that runs a task's checks (`db`, `prefs`, `file`, `observe`, `foreground`,
   `log`, `network`, `answer`) through existing methods and returns per-check results and a score.
   Includes a root fallback for `db` on images with root, and a reliability test that checks one
   state 20 times. Depends on: the gym task format issue above; related #2511.

4. **`api: gym_run — run a task suite over a broker pool with app-scoped resets`**
   A long-running task method that opens a pool for a suite's requirements, runs each episode under a
   session (fixture, agent hand-off, checks, reset ladder from the task's rung), and reports scores
   with per-phase timings from receipts. Depends on: #2461, #2462, #2464, #2465, #2466, #2468.

5. **`gym: SimeeEnv — an AndroidWorld AsyncEnv over simee serve, Android and iOS`**
   A Python package implementing AndroidWorld's `AsyncEnv` over the JSON-lines socket, mapping
   `screenshot` and `observe` to its `State` and its JSON actions to API calls, with `reset` from the
   broker. Done when one agent runs the same ten tasks on an Android and an iOS device. Depends on:
   #1100, #2465.

6. **`bench: gym episodes per hour, reset latency and devices per host against the stock emulator`**
   A `scripts/bench/` script under the quiet-host protocol that runs an AndroidWorld subset with one
   fixed agent on the stock emulator and on emu, and records reset latency per rung, steps per second
   and settled devices per host in `docs/benchmarks.md`. Depends on: the gRPC issue above; #226,
   #1100; snapshot rows after #173.

The device clock a date-dependent task needs is already #2446; the gym depends on it rather than
filing a new method.
