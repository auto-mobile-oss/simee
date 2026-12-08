# Session broker

The design for #2460 (epic #2421, under #2415). AutoMobile's daemon session broker moves into
simee whole (owner decision, 2026-12-08, #2415): requirements, device pools and sizing,
admission, leases and ownership, a per-device mutation journal with revert on release,
keep-awake, receipts and plan execution. AutoMobile becomes a client of it. This document fixes
the model, the API, storage and recovery so the implementation issues in milestone 21 (#2461 to
#2469) can be built in order without re-deciding them.

What AutoMobile has, and what is not ported:

| AutoMobile | Where (`kaeawc/auto-mobile`) | In simee |
| --- | --- | --- |
| Requirements: pure parsing, normalization, defaults, pool matching | `src/daemon/sessionBroker/requirementCapability.ts`, `brokerPoolMatch.ts`, `docs/how-it-works/session-requirements.md` | `sim_core::broker::requirement` |
| Admission: reuse, create, evict, wait, refuse; session and device caps | `sessionBroker/admission.ts`, `brokerAdmission.ts` | `sim_core::broker::admission`, fed by `sim-host` |
| Sessions, receipts, timing, stats, exports, request replay | `sessionBroker/{broker,service,store,sqliteStore,sqliteReceipts,timing*}.ts` | `sim-broker` (store, service), `session_*` methods |
| Device claims, owner liveness, observers, per-device serial queue | `deviceClaims.ts`, `registry/ownerLiveness.ts`, `observerSessionRegistry.ts`, `socketServer/keyedSerialQueue.ts` | Leases (`device_lease*`) and the dispatcher's per-device queue |
| Pool: warm devices, idle expiry, replacement, quarantine, autostart | `devicePool.ts`, `devicePoolParts/*`, `idleDeviceReaper.ts`, `poolConfig.ts`, `deviceAutoStart.ts` | `sim_core::broker::pool` (policy), `sim-broker` (mechanics) |
| Mutation journal, baselines, keep-booted cleaning, resets | `deviceMutation*.ts`, `session*Cleanup.ts`, `sessionBroker/android*Reset*.ts`, `ios*Reset.ts`, `docs/how-it-works/session-broker-device-mutation-journal*.md` | `journal*` methods, `reset` |
| Keep-awake, autolock, appearance sync | `utils/KeepScreenAwakeManager.ts`, `deviceAutolockManager.ts`, `appearanceManager.ts` | `screen_awake`, `appearance {follow_host}` (journaled) |
| Plan execution and timings | `server/planTools.ts`, `planExecutionOrchestrator.ts`, `ExecutionTracker*` | `sim_core::plan`, `plan_*` methods |
| Receipt and registry storage | `src/db/*`, `sessionBroker/registry/*` (SQLite, 17 migrations) | One SQLite database under the state directory |
| MCP proxy, reconnect, auth tokens, daemon start/stop, slot retirement | `daemonMcpProxy.ts`, `mcpProxy/*`, `daemonCore/*`, `manager/*` | Not ported: `simee serve` and `simee mcp` already are these |

What simee already has and this builds on:

| Mechanism | Where | What the broker takes from it |
| --- | --- | --- |
| The method table, effects, toolsets | `crates/sim-api/src/methods.rs` (`METHODS`), `catalog.rs` (`Effect`) | Every broker capability is a method; `Effect::Read` versus the rest decides what a lease guards |
| Host verdict and admission, the farm queue and ceiling | `crates/sim-host/src/{verdict,admission,farm}.rs`, `sim-api`'s `admitted`, `farm.rs`; [farm.md](../farm.md) | Every device the broker boots goes through them |
| OS file locks as liveness | the farm queue's `.lock` files, the recorder's `owner.lock` ([api.md](../api.md) "Recordings") | A process holding a lock is alive; the kernel drops it on any exit |
| Leases with a secret token | `record_start`'s `lease_s` and `lease_token` | The token shape, renew-by-token, never echoed |
| Goldens, clones, parking, erase | `golden_ensure`, `clone`, `boot_many {clone_from}`, `park`/`unpark`, `erase` | Pool warm-up and reset |
| Creator tags | `create`/`clone`'s `created_by` (#1495) | Pool devices are tagged, so `reclaim` and `devices` see who made them |
| The per-connection `Session` | `sim_api::Session` | Where a connection-bound lease lives; renamed internally (below) to avoid two meanings of "session" |
| MCP policy and confirmation | [mcp-safety.md](../mcp-safety.md) | Force takeover confirms; `@leased` joins `@created` |

## Where it lives

- **`sim-core`** (`broker/` and `plan/` modules, pure, unit-tested on every host): the requirement
  model and matching, the lease state machine, the admission decision, the pool policy, the
  journal's planning (what to revert, in what order, what makes a device dirty), the recovery
  decisions, percentiles for stats, and the plan format (#2467). No I/O, no clock: every function
  takes `now` and a snapshot. This follows AGENTS.md's rule for pure logic.
- **`crates/sim-broker`** (new, owner decision): the SQLite store and its migrations, the service
  (transactions, the maintainer pass, liveness probes, timers), and a `DevicePort` trait through
  which it asks for device work (`call(method, params) -> Result<Value>`). No FFI and no `unsafe`;
  it builds on macOS, Linux and Windows. It does not depend on `sim-api`.
- **`sim-api`**: the `METHODS` rows, `schema.rs` types, the catalog effects, and the dispatcher
  hook (lease check, per-device queue, journal recording). It implements `DevicePort` with its own
  dispatcher, so a pool boot, a revert or a plan step runs exactly as a client's call would, with
  the same `backend` selection, events track and watcher pokes.
- **Front ends**: nothing broker-specific in `sim-mcp` beyond `tools::LONG_RUNNING` entries and the
  policy's `lease` argument; the CLI gets subcommands that call the methods; the desktop shows
  ownership (#2494).

`sim_api::Session` (per-connection backend state) is renamed `Conn` inside `sim-api` when #2461
lands, so "session" means one thing in simee: the broker's.

## Concepts and their lifetimes

```text
requirement ──session_open──▶ session ──holds──▶ lease ──on──▶ device ◀──member of── pool
                                 │                 │
                                 │                 └──owns──▶ journal entries (prior values)
                                 ├──runs──▶ plan run ──▶ steps (method calls under the lease)
                                 └──ends──▶ receipt (acquisition and release timing, outcome)
```

### Requirement

What a client needs, never which device: `{platform, form_factor?, sub_platform?, hardware?, os?,
apps?, state?}`. `hardware` is `{exact: <device type or AVD profile>}`, `{archetype: phone |
tablet | foldable | duo | watch | tv | ...}` (simee's form factors, validated with `Kind::new`) or
omitted; `os` is `{exact | major | minimum: "<dotted version>"}` or omitted, compared
numerically as AutoMobile does (`27.0` equals `27.0.0`; API levels and QPR labels are not
versions). `apps` are installed after acquisition, `state` names a baseline (a golden or
snapshot). Host defaults fill omitted fields (`broker_config`'s `defaults`: omitted hardware to an
archetype to an exact model; omitted OS to a predicate), never "the newest installed".

A requirement exists only inside a request: it is stored with the session it produced, with its
normalized form, the defaults version and catalog revision used, and which fields were defaulted
(AutoMobile's provenance). `sim_core::broker::requirement::from_automobile_v1` converts
AutoMobile's `SessionDeviceRequirement` (`schemaVersion: 1`), so `session_open` accepts either,
and AutoMobile's documented examples are its test fixtures.

### Lease

Exclusive control of one device by one holder. Fields: `id` (`lse-` and 12 hex digits),
`device` (UDID or AVD name), `incarnation` (below), `owner` (a label: `automobile:<run>`,
an MCP client's name, `desktop`, `pool:<name>`), `token` (128 random bits, returned once by the
call that made it, stored as a SHA-256 digest), `bind` (`ttl` or `connection`), `expires_at`,
`session` (if a session made it), `state`.

```text
           acquire                    release / expiry / holder gone
 (none) ──────────▶ held ─────────────────────────────▶ releasing ──▶ released
                     │  ▲ renew (any call with the token)     │
                     │  └──────────────────────────────────────┘ (revert fails: device dirty,
                     │                                            disposition escalates)
                     └── force (another client) ──▶ releasing (old holder gets `lease_taken`)
```

- `bind: "ttl"` (the default): lives until `expires_at` (`ttl_s`, default 300, at most 86400);
  every call that presents the token renews it, so an active client never renews by hand. It
  survives a `simee serve` restart, because it belongs to the client, not the process that served
  it.
- `bind: "connection"`: also ends when the connection that made it closes or its process exits
  (the holder lock, below). Refused from a one-shot CLI call, whose connection ends at once.
- A device's pool holds an idle member under a lease owned by `pool:<name>`, so every other
  client sees it as taken and the broker hands it over by transferring the lease.
- The incarnation is `<device id>@<generation>`: the generation is the device's creation time as
  simee records it (an AVD's `config.ini` mtime at create or clone, a simulator's creation date).
  A device deleted and re-created under the same name is a new incarnation, so nothing recorded
  for the old one applies to it. A reboot keeps the incarnation; journal entries for boot-volatile
  state carry the boot id they were made under.

### Session

A requirement satisfied: one device, one lease, a receipt. `id` (`ses-` and 12 hex digits),
`request_id` (the client's, for replay), `owner`, `requirement` (with provenance), `profile` (the
exact device type or AVD profile and OS it got), `lease`, `pool`, `backend` (the default for calls
under its lease), `state`.

```text
 requested ─▶ admitting ─▶ acquiring ─▶ ready ─▶ releasing ─▶ resetting ─▶ released
     │            │            │          │                       │
     └────────────┴────────────┴──────────┴──▶ failed             └─▶ released (device destroyed
                                                                       or quarantined)
```

- `request_id` makes `session_open` idempotent: the same id and the same parameters return the
  stored receipt (ready, pending or failed) and never acquire a second device; the same id with
  different parameters is `request_id_conflict`. A new attempt needs a new id (AutoMobile's rule).
- Ending: `session_close`, the lease's expiry or holder exit, or the device lost (`device_lost`,
  with a `device_incident`, #2469). Every end runs the same release: journal revert, then the
  disposition (below), then the receipt is final.
- A session outlives the process that opened it whenever its lease does (`ttl`).

### Pool

A named set of devices kept for one requirement: `{name, requirement, warm_min, max, idle_ttl_s,
reset, max_uses, park}`. Members are devices the broker created (tagged `created_by:
"broker:<pool>"`); simee never adopts, resets or deletes a device it did not create for a pool.
Each member has a state: `creating`, `warming` (booting and settling), `idle` (leased to
`pool:<name>`, parked where the platform allows), `assigned` (leased to a session), `resetting`,
`quarantined`, `destroying`. A pool lives until `pool_delete`; its members until they are reaped,
retired at `max_uses`, quarantined or deleted with the pool.

Requests without a pool name use the default pool for their normalized requirement, created on
first use with `warm_min: 0` (AutoMobile's default is zero pooling: a released device is
destroyed). Pools are what turn a release into a warm device for the next session.

### Journal entry

A prior value recorded before a setter runs on a leased device, so the lease's end can put it
back. `seq` (SQLite's, for reverse order independent of clocks), `lease`, `incarnation`, `kind`
(the setter's key space: `setting:<ns>:<key>`, `locale`, `appearance`, `screen_awake`,
`app:<id>`, `permission:<app>:<perm>`, `location`, `status_bar`, `network_shape`, ...), `key`,
`prior` (tagged: `{value: ...}`, `{absent: true}` or `{unobservable: "<why>"}`), `method` and
`backend_used` of the setter, `boot_id` for boot-volatile kinds, `state` (`intent`, `applied`,
`failed`, `reverted`, `revert_failed`).

- First write per `(lease, kind, key)` wins: a second `locale` change keeps the original prior.
- `intent` is written in the same transaction that admits the call, before the setter runs;
  `applied` or `failed` after it returns. An entry left at `intent` by a crash is reverted anyway:
  a revert writes the absolute prior, so it is harmless if the setter never ran.
- An `unobservable` prior (a raw `exec`, an `uninstall` of an app the device came with, `erase`,
  a secure lock screen) cannot be reverted: it marks the lease's device **dirty**, which forces
  the disposition past `journal` (below).
- Entries live as long as their lease plus the receipt retention; priors can hold user data
  (preferences, clipboard), so they are never logged, never in the audit log, and the `journal`
  method redacts them unless `reveal: true` (as `recording_events` does).

### Plan run

One execution of an AutoMobile YAML plan under a session's lease: `id` (`run-` and 12 hex digits),
`session`, `plan` digest, `params`, `state` (`running`, `passed`, `failed`, `canceled`,
`interrupted`), steps with their method, timing, retries and failure artifacts (screenshot,
observe frame). Lives until the receipt retention ends; its artifacts live under
`<state dir>/broker/plans/<run>/`.

### Receipt

The durable record of a session: acquisition (`admission`: `reuse`, `create`, `evict-then-create`,
`wait`; the host verdict and reasons at admission; phases `queue_ms`, `admission_wait_ms`,
`create_ms`, `boot_ms`, `settle_ms`, `ready_ms`, `total_ms`, unmeasured phases omitted, never 0)
and release (`disposition`, `outcome`, `revert` counts, phases, `fallback_reason`). Kept 30 days,
then pruned; `broker_stats` reads them (p50/p90 per profile, reuse hit rate, fallback rate).

## API

All methods go in `sim-api`'s `METHODS` with their platforms, parameters typed in `schema.rs`,
effects in `catalog.rs`, rows in [api.md](../api.md) and [mcp.md](../mcp.md); the MCP tools come
from the table. Methods that can wait for many seconds are in `tools::LONG_RUNNING` (marked "(task)").

### Two parameters every device method gains

- `lease`: the lease token. The CLI reads it from `--lease` or `SIMEE_LEASE`. A call on a leased
  device whose effect is not `Read` must carry the holder's token, else it fails with
  `device_owned_by_other` naming the owner label, the session and `expires_at` (never the token).
  Presenting the token renews the lease. A call on an unleased device needs no token (today's
  behavior; see "Strict mode" in the questions).
- `backend` (#2428): unchanged by the broker, except that a call under a session's lease that
  omits it uses the session's `backend`.

### Leases (#2461)

| Method | Effect | Parameters | Result |
| --- | --- | --- | --- |
| `device_lease` | Set | device, owner?, ttl_s?(300), bind?(ttl\|connection), journal?(true), force?(false), confirm? | id, token, device, owner, expires_at, `took_over` (the previous owner) |
| `device_lease_renew` | Set | lease (token), ttl_s? | expires_at |
| `device_lease_release` | Act | lease, disposition?(journal) | the release report (revert counts, disposition outcome), or `cleanup_pending` |
| `device_leases` | Read | device? | every live lease: id, device, owner, session, bind, expires_at, journal size, dirty (no tokens) |

`force` takes a held device: the old holder's lease goes to `releasing` (its journal is reverted
first, so the taker starts from the state before the old holder), and the old holder's next call
fails with `lease_taken` naming who took it. Over MCP, `force` is destructive and needs
confirmation. A non-holder's reads (`screenshot`, `observe`, `watch`, `logs`, ...) always run:
watching a leased device needs no registration, so AutoMobile's observer sessions have no
counterpart.

### Journal (#2462)

| Method | Effect | Parameters | Result |
| --- | --- | --- | --- |
| `journal` | Read | lease, reveal?(false) | entries in order: seq, kind, key, method, backend_used, state, prior (redacted unless reveal); dirty and why |
| `journal_revert` | Act | lease, to_seq?, backend? | each step's outcome and backend_used; the lease stays held |

Which methods journal is data, not code in each method: `sim_api::journal::COVERAGE` lists every
method whose effect is not `Read` as `Journaled(prior reader)`, `Dirty(reason)` (it can't be
reverted, so it marks the device dirty) or `Exempt(reason)` (transient: a tap, a key). A test fails
a method missing from it, as the catalog's test does for effects. A prior reader is another
method's read half: #2444's settings read before its put, `appearance`'s current mode before a
mode change, `apps` before `install`.

### Keep-awake and appearance (#2463)

| Method | Effect | Parameters | Result |
| --- | --- | --- | --- |
| `screen_awake` | Set | device, on, backend? | prior (stay-on and timeout on Android, autolock on iOS), backend_used |
| `appearance` | Set | device, mode? \| follow_host?, backend? | today's result, plus `following` |

Both journal their priors, so a lease's end restores them. `follow_host` registers the device with
the host appearance watcher of the maintainer (below) and ends with the lease.

### Reset (#2464)

| Method | Effect | Parameters | Result |
| --- | --- | --- | --- |
| `reset` (task) | Destroy | device, to(journal\|clean_apps\|baseline\|golden), backend?, confirm? | outcome, phases, backend_used, `fallback` |

The same steps are the release dispositions, tried in order until one leaves the device clean and
healthy (`settle` passes, readiness probes answer):

1. `journal`: revert every entry. Clean unless the device is dirty or a revert failed.
2. `clean_apps`: uninstall apps the session installed, revert runtime grants, clear clipboard,
   restore locale, time zone and keyguard (AutoMobile's keep-booted and iOS minimal cleaning).
3. `baseline`: Android: clone the pool's golden AVD over the member (VM snapshot restore when #173
   lands); iOS: re-clone from the golden (#1100).
4. `destroy`: delete the device; the pool replaces it.

A pool's `reset` names where the ladder starts; `max_uses` retires a member straight to `baseline`
or `destroy`. A device that fails `baseline` twice in a row is quarantined (kept, leased to
`quarantine`, listed with its reason) rather than retried forever.

### Sessions (#2465)

| Method | Effect | Parameters | Result |
| --- | --- | --- | --- |
| `session_open` (task) | Act | requirements, request_id?, owner?, pool?, ttl_s?(300), bind?, admission?(wait\|refuse), timeout_s?(600), backend?, apps? | session id, lease token, device, profile, receipt (`ready`), or a pending/failed receipt |
| `session_status` | Read | session? \| request_id? | the receipt as it stands |
| `session_close` (task) | Act | session, lease, disposition?, reply_budget_s?(30) | the final receipt, or `cleanup_pending` past the budget (the release goes on) |
| `sessions` | Read | state?, owner? | sessions with device, owner, state, age |
| `session_requirement_check` | Read | requirements | normalized and resolved requirement, or the refusal code, without acquiring anything |
| `broker_config` | Set | defaults?, limits?(session_cap, device_cap, reset_boots), strict? | the config in force |
| `broker_stats` | Read | window_s?(86400), limit? | per profile: counts, p50/p90 per phase, reuse hit rate, fallback rate, retirements |

Refusals carry a code, `retryable` and, when retryable, `retry_after_ms`: `invalid_requirement`,
`unsupported_hardware`, `missing_runtime`, `runtime_incompatible` (not retryable);
`session_cap`, `device_cap`, `host_hold`, `host_backoff`, `catalog_unavailable`,
`broker_maintenance` (retryable).

### Pools (#2466)

| Method | Effect | Parameters | Result |
| --- | --- | --- | --- |
| `pool_set` | Set | name, requirements, warm_min?(0), max?, idle_ttl_s?(1800), reset?(journal), max_uses?(20), park?(true) | the pool |
| `pools` | Read | name? | each pool, its members and their states, and what the policy plans next |
| `pool_drain` (task) | Destroy | name, confirm? | each idle member destroyed or `cleanup_pending`; assigned members finish their sessions first |
| `pool_delete` | Destroy | name, confirm? | drains, then forgets the pool |

### Plans (#2467, #2468)

| Method | Effect | Parameters | Result |
| --- | --- | --- | --- |
| `plan_validate` | Read | plan (YAML text or path) | steps mapped to methods, or errors with line and column |
| `plan_run` (task) | Danger | session \| device, lease, plan, params?, retries?, screenshots?(on_failure) | run id, per-step timing and outcome, artifacts |
| `plan_status` | Read | run | the run as it stands |
| `plan_cancel` | Act | run | stops after the step in progress |
| `plan_runs` | Read | session?, limit? | recent runs |

A step is a method call made through the dispatcher with the run's lease, so every rule above
(lease, journal, backend, admission) applies to it unchanged.

### Feeds and incidents (#2469)

`watch {feed: perf | failures | logs}` serves them with observe's cursor long-poll; a lost device
leaves a `device_incident` row in the broker store (exit reason, `emu.log` tail, last frame path),
read by `device_incidents {device?}`. Nothing here differs from #2469's own notes.

### The backend rule (#2428)

- Bookkeeping methods (`device_lease*`, `session_*`, `sessions`, `pool*`, `broker_*`, `journal`,
  `plan_validate`, `plan_status`, `plan_runs`) touch no device: METHODS declares them `host`, a
  third declaration #2428's check accepts alongside `native` and `stock`.
- Device-touching methods (`screen_awake`, `appearance`, `reset`, `journal_revert`) take
  `backend` and report `backend_used` per step, as #2428 specifies.
- A journal entry records the setter's `backend_used`; its revert uses the same path first. The
  never-fall-back-after-a-write rule applies per revert step: a native revert that may have
  written and failed is not retried on stock; the entry ends `revert_failed`, the device is dirty
  and the ladder moves on.
- `session_open`'s `backend` is stored with the session and applies to calls under its lease that
  omit one, and to the reset and boot work the broker does for that session.

## Concurrency

### Who runs the broker

Several simee processes of one user act on the same devices: a `simee serve`, `simee mcp`
processes (one per stdio client), the desktop (in process), and CLI calls that run in the caller
when no matching server is up. None of them is the broker; each is a peer on the one store, and
SQLite's write transactions (`BEGIN IMMEDIATE`, WAL, a busy timeout) order them. This avoids an
owner process and a socket every other process must reach (the recorder's model), which has no
Windows form yet.

- **Holder locks.** Each process that holds connection-bound leases or runs broker work keeps
  `<state dir>/broker/holders/<pid>-<nonce>.lock` under an exclusive OS lock for its lifetime, and
  writes that path into the rows it owns. A row's process is alive exactly while its lock is held;
  the kernel drops it on any exit, so a killed process is detected on every OS without pid reuse
  or start-time probes.
- **The maintainer.** One process at a time holds `<state dir>/broker/maintainer.lock` and runs
  the periodic pass (every 5 s, and at once when a transaction leaves work): expire leases, finish
  releases, run the pool policy, recover interrupted operations, follow host appearance.
  `simee serve`, `simee mcp --http` and the desktop try to take it at start; a process that is
  not the maintainer and finds the lock free when it opens the store runs one pass inline under a
  deadline (an `Instant`, 2 s for a CLI call) and lets go.
- **Device work out of transactions.** A transaction claims an operation (state to `releasing`,
  `op_holder` to its lock path) and commits; the device work then runs without the database
  locked; a second transaction records the outcome. A claim whose holder lock is free is work
  for the maintainer to resume.

### Per-device order

Mutating calls on one device run one at a time, in arrival order within a process, and mutually
exclusive across processes: a FIFO ticket queue per device in each process, then
`<state dir>/broker/devices/<id>.lock` held for the call. Reads never queue. This generalizes the
iOS `pointer-mark.lock` (#2192), which stays for the pointer mark's own state. Order across
processes is not guaranteed FIFO (OS locks are not fair); one lease holder's calls usually come
through one process, where it is. A plan run takes no device lock as a whole: each step queues
like any call, so a holder's other calls interleave between steps.

### Admission order

Within the store, admission is one write transaction that reads the snapshot (sessions, members,
caps) and records its decision, so two `session_open`s on different processes never both take
the last idle member or both pass a cap. Boots it decides on then join the farm queue
([farm.md](../farm.md) "Queued boots and the ceiling") like any other `admission: "wait"` boot.

## Admission and the host verdict

`sim_core::broker::admission::decide(snapshot, request, verdict) -> Decision` is pure. In order:

1. Normalize and resolve the requirement; an unsatisfiable one is refused now, before anything is
   reserved (not retryable).
2. `session_cap` reached: `wait` queues the request (it holds no device), `refuse` fails retryable.
3. An idle pool member that matches: **reuse**. It adds no host load (admission already counts a
   booted device as free), so it is admitted under every verdict, `backoff` included; a parked
   member is unparked.
4. A member of a matching pool is resetting and its reset p90 is below the profile's create p50
   plus boot p50 (both from receipts in the last 24 h): **wait** for it, bounded by that estimate
   and `timeout_s` (AutoMobile's reset wait; off until there are samples).
5. **Create**, which costs host capacity:
   - `device_cap` reached: **evict** the oldest idle member of any pool, then create; with no idle
     member, wait or refuse.
   - Then `sim-host`'s admission for one device of the resolved kind (the verdict now plus the
     prediction, the farm ceiling included):
     - `admit`: boot now (through the farm queue).
     - `hold`: `admission: wait` waits in the farm queue until `admit` or `timeout_s`;
       `refuse` fails retryable `host_hold` with the reasons.
     - `backoff`: never create now. `wait` keeps waiting (a backoff can clear); `refuse` fails
       retryable `host_backoff`.
6. The receipt records the decision, the verdict and every reason at each check, and how long
   each wait took.

The verdict also drives the pool policy, so warm devices never compete with sessions for the host:

- Warm-up boots (to reach `warm_min`) and replacements run only under `admit`, with
  `admission: "refuse"`, and only while no session is waiting: they never queue ahead of a
  session.
- Under `hold`, warm-up stops; idle members stay.
- Under `backoff`, the maintainer also parks idle iOS members that are not parked and shuts down
  idle members above `warm_min`, oldest first, one per pass, until the verdict is `hold` or
  better.

Over MCP, `session_open` follows the server's admission rule ([mcp-safety.md](../mcp-safety.md)
"Host-health admission"): an agent's call that doesn't say gets `refuse`, and it may ask for
`wait`.

## Crash recovery

The store is the only authority; no process keeps state it can't rebuild from it. Every
transition is a transaction; every operation that does device work has a durable claimed state
(`acquiring`, `releasing`, `resetting`, `destroying`) and is idempotent to resume.

- **A lease held by a dead client.** A `ttl` lease lapses at `expires_at`; a `connection` lease
  ends when its holder lock is free. The maintainer then releases it as `session_close` would:
  revert, disposition, final receipt with `outcome: "owner_lapsed"` or `"owner_exited"`. If no
  simee process is running when a client dies, this happens at the next one's first pass.
- **`simee serve` restarts.** `ttl` leases and their sessions carry on: the client reconnects to
  the new server (or calls in its own process) and keeps presenting its token. `connection`
  leases of the old process end with it and are released by whoever maintains next. A clean
  shutdown releases its own `connection` leases before it exits, within its drain deadline;
  what doesn't finish is left claimed and resumed. This replaces AutoMobile's restart handoff:
  there is nothing to hand off, since the new process reads the same rows.
- **Interrupted operations.** At each pass, a row in a claimed state whose `op_holder` lock is free
  is resumed: `acquiring` checks the device (exists, booted, settled) and finishes or fails the
  session and returns the device to its pool's ladder; `releasing` continues the revert from the
  first entry not `reverted`; `resetting` restarts the current rung of the ladder; `destroying`
  deletes again (absence is success). A device is never published `idle` by recovery without
  passing the health check, and recovery never promotes an interrupted device to clean.
- **Journal replay.** Entries in `intent`, `applied` or `failed` are reverted in reverse `seq`
  order; `reverted` ones are skipped, so a replay after a crash mid-revert finishes the rest.
  Entries of another incarnation are dropped (the device they describe is gone), and
  boot-volatile entries whose `boot_id` differs from the device's are skipped (the reboot already
  undid them). An entry whose kind this build doesn't know is kept and makes the device dirty: it
  is never reinterpreted.
- **A device lost.** A pool member or leased device that no longer exists, or an emulator that
  exited without a shutdown: the maintainer records a `device_incident`, fails the session with
  `device_lost`, and the pool replaces the member.
- **Plan runs.** A run whose runner's holder lock is free ends `interrupted` with the last step
  recorded. Plans aren't idempotent, so runs are never resumed; the client starts a new one.
- **Schema versions.** The store records its schema version and every writer's build. A build
  that finds a newer schema refuses broker methods with `broker_schema_newer`, naming the version
  and the build that wrote it. The `leases` table only ever gains columns, so every build that
  knows leases still enforces them on a newer store: an old desktop never drives a device a new
  `simee serve` leased to someone else.

## Storage

One SQLite database, `<state dir>/broker/broker.db` (WAL, `synchronous=NORMAL`, owner-only mode,
busy timeout 5 s), beside the holder and device locks. `$SIMEE_STATE_DIR` moves it, as it moves
everything else; without a state directory the broker methods say so and leases can't be taken.
Tables: `schema`, `config`, `leases`, `sessions` (requests and receipts), `journal`, `pools`,
`members`, `plan_runs`, `plan_steps`, `incidents`. Plan artifacts are files under
`broker/plans/`; the perf store gets each run's step timings as a series (#2468).

Why SQLite and not JSON lines under the state directory (simee's other state):

- **Peers without an owner.** Several processes write the same records (a lease taken in
  `simee mcp`, revert claimed by the desktop's maintainer). SQLite's locking makes each
  transition atomic across processes; JSON-lines files would need a lock-guarded
  read-modify-write per file and a write-ahead log of our own to make a lease, a session and a
  journal entry change together.
- **Record-before-act.** A journal entry must be durable before its setter runs and change state
  after it; a lease's claim and the device lock's order matter on crash. One transaction says it.
- **Queries.** Receipts in a time window by profile (stats), entries by lease in reverse order,
  members by state and idle age, retention pruning: indexes, not a scan of every file.
- **Migrations.** Versioned schema changes with a refusal for a newer store (above).
- AutoMobile's broker reached the same answer for the same reasons (one SQLite registry with
  immediate transactions for cross-process admission).

The dependency, per AGENTS.md's workspace rules: `rusqlite` in root `[workspace.dependencies]`
with `default-features = false` and no features, referenced by `sim-broker` only with
`{ workspace = true }`. It links the SQLite every host already has, so no C is compiled and the
cross-target clippy runs stay toolchain-free:

- macOS: the system `libsqlite3` (no feature).
- Windows: `winsqlite3.dll`, part of Windows 10 and later (feature `winsqlite3`, added in
  `sim-broker`'s `[target.'cfg(windows)'.dependencies]`).
- Linux: the system `libsqlite3` (no feature); an opt-in `sim-broker` feature `bundled-sqlite`
  turns on rusqlite's `bundled` for a build that wants a pinned SQLite.

The schema uses only SQL these versions all have (no `STRICT` tables, no `RETURNING`). Other
features of rusqlite (serde, chrono, backups) stay off: rows are mapped by hand to `sim-core`'s
types.

## How clients see ownership

| Client | Takes leases | Sees |
| --- | --- | --- |
| CLI | `simee lease <device> [--ttl 600]` prints the token; `export SIMEE_LEASE=...` makes later commands its holder; `simee session open --requires '<json>'`, `simee session close` | `simee devices` and `simee info` show `leased by <owner> (session ..., expires in ...)`; `simee leases`, `simee sessions` |
| `simee serve` (JSON lines) | Per call, with `lease`; `bind: "connection"` ties a lease to the socket connection | The same fields in `devices`/`info` (`lease: {owner, session, expires_at}`) |
| MCP | Leases the server took for a client are bound to that client's MCP session; the server adds the token to that client's later calls, so an agent never handles it | `simee://sessions` and `simee://leases` resources with change notifications; the policy pattern `@leased` (the devices this client holds), beside `@created`; `force` asks for confirmation |
| Desktop | No lease to watch or drive an unleased device; "Take control" takes one (`owner: desktop`) | A holder badge on the device, input disabled while another client holds it with "Take over" (`force`, with confirmation), a pool and session list (#2494) |
| AutoMobile | `session_open` per test or agent session, `bind: "ttl"` renewed by its calls | Its own sessions; `device_owned_by_other` when it names a device it doesn't hold |

A refusal always names the holder's label, its session and when the lease ends, and how to take
it (`force`), never the token. The MCP policy's argument allowlist gains `lease` and `backend` so
a client under a policy can send them.

## What AutoMobile keeps

Almost nothing of the broker:

- **Its agent-facing tool layer** (tool names, response shaping, prompts) until its MCP server
  is a thin pass-through to `simee mcp`. Each tool call carries the session's lease.
- **The execution owner's lifetime.** The process that runs a test or an agent session opens the
  simee session, keeps its lease alive by calling (or `device_lease_renew` when idle longer than
  the TTL) and closes it; on its exit the TTL ends the lease. AutoMobile's keeper heartbeat
  becomes this.
- **Its session config document** (`AUTOMOBILE_SESSION_CONFIG`), translated to `session_open`
  (or sent as is, through `from_automobile_v1`).

Requirements, defaults and catalogs, pools, admission, receipts and stats, the journal and
resets, keep-awake, appearance sync and plan execution all live in simee.

## Migration from AutoMobile's daemon

The two must never both broker the same device. The steps keep AutoMobile working throughout:

1. **Primitives, AutoMobile still brokering** (#2461 to #2464). AutoMobile's daemon takes a simee
   `device_lease` on each device it assigns and passes the token, so simee's other clients
   (desktop, other agents) see it as held. It switches its setters, keep-awake and resets to
   simee's journaled methods one family at a time; its own journal shrinks as simee's grows.
2. **simee as the provider** (#2465, #2466). AutoMobile gains a provider switch: with it, its
   `daemon/prepareSession`, `sessionRequestStatus`, `releaseBrokerSession` and
   `sessionRequirementCapability` call `session_open`, `session_status`, `session_close` and
   `session_requirement_check`. Its operator JSON (limits, defaults, reuse modes) converts to
   `broker_config` and `pool_set` calls (a `sim-core` converter with AutoMobile's documented
   configs as fixtures; `simee broker import-config <file>`). Before switching a host, AutoMobile
   drains its own pool (`daemon/drainBrokerPool`): simee never adopts its `ambroker-*` devices,
   and its receipts stay in its own database.
3. **Plans** (#2467, #2468). AutoMobile's plan tools and the runners (#2490, #2491) send plans to
   `plan_run`.
4. **Feeds, then removal** (#2469). With failures, perf and logs on `watch`, AutoMobile deletes
   `src/daemon/sessionBroker/`, `sessionManager/`, `devicePool*`, the claim and observer
   registries and their SQLite migrations, and its MCP server becomes a client of simee's.

Environment variables map as follows: `AUTOMOBILE_SESSION_BROKER_CONFIG` to `broker_config` and
`pool_set` (state, not an environment variable); a per-CI-job isolation suffix to
`SIMEE_STATE_DIR` (one broker, queue and ceiling per state directory).

## Implementation order

Ordered by what blocks what; each issue's own "Done when" stands, with the changes listed under
it to bring it in line with this design (the issues still need these edits).

| # | Issue | Lands | Changes to the issue |
| --- | --- | --- | --- |
| 1 | #2428 backend selection | prerequisite (outside `area:broker`) | Accept a `host` declaration for bookkeeping methods |
| 2 | #2461 leases and per-device order | `crates/sim-broker` with the store, schema v1, holder locks and the maintainer; `sim_core::broker::lease`; the `lease` parameter; `device_lease*` methods; the dispatcher check and per-device queue; `Session` renamed `Conn` | Store lands here (the `b-store` placeholder in #2465 is this issue); no observer registration (reads are open); MCP policy allowlist gains `lease`; `@leased` |
| 3 | #2462 journal | `journal`, `journal_revert`, `COVERAGE` and its test, entry states, incarnations, boot-volatile kinds, redaction | Journal belongs to a lease (`device_lease {journal}`), no separate start |
| 4 | #2463 keep-awake, appearance | `screen_awake`, `appearance {follow_host}` on the journal; the host appearance watcher in the maintainer | "Restored on server exit" becomes: on lease end; a `ttl` lease survives a server restart, so its keep-awake does too |
| 5 | #2464 reset | `reset` and the disposition ladder; quarantine | The ladder is also the release disposition |
| 6 | #2467 plan format | `sim_core::plan` (pure; can start any time after this design) | Choose a YAML parser that reports line and column (open question 4) |
| 7 | #2466 pools | `sim_core::broker::pool`, `pool_*` methods, warm-up and shedding by verdict | Warm-up uses `admission: refuse` and yields to waiting sessions; `backoff` sheds idle members |
| 8 | #2465 sessions | `session_*`, `sessions`, `session_requirement_check`, `broker_config`, `broker_stats`, receipts, `from_automobile_v1`, the config converter, restart recovery tests | Storage is SQLite (decided here); `request_id` replay; refusal codes |
| 9 | #2468 plan runs | `plan_*` methods over the dispatcher, run rows, artifacts, perf series | Runs are not resumed after a crash (`interrupted`) |
| 10 | #2469 feeds and incidents | `watch` feeds, `device_incident(s)` rows in the broker store | Incidents live in the broker store |
| 11 | #2494 desktop ownership | Holder badge, take over, pools and sessions view | Reads `device_leases`, `sessions`, `pools` |

#2463 to #2465 can proceed in parallel once #2462's journal hook exists; #2467 is independent of
all of them.

## Not in this design

- Physical devices (#2425, #2426): a lease and journal work on any device simee can name; pools
  create only virtual devices.
- Remote devices served by another host's broker (AutoMobile's `session-broker-remote-devices.md`):
  a later issue; a remote client today reaches a broker through `simee mcp --http`.
- Pinned exports (`prepareId`/`requestDigest`): `request_id` replay covers the case AutoMobile
  used them for; add them only if a client needs a receipt past the 30-day retention.
- One broker across state directories: two state directories are two brokers that can't see
  each other's leases, as two farm queues can't.

## Open questions for the owner

1. **SQLite linking.** The default links the system SQLite on every host (macOS `libsqlite3`,
   Windows `winsqlite3`, Linux `libsqlite3`) so no C is compiled and cross-clippy stays
   toolchain-free; a pinned, bundled SQLite is an opt-in feature. Bundle by default instead (one
   SQLite version everywhere, at the cost of a C build and the Linux cross-clippy from macOS)?
2. **Strict mode.** Unleased devices stay free for any client, as today. AutoMobile's broker mode
   refused any device call outside a granted session. Offer that as `broker_config {strict:
   true}` (every mutating device call needs a lease), off by default, or make it the default
   once AutoMobile is on simee?
3. **No adoption.** simee never adopts AutoMobile's `ambroker-*` devices or its receipts: a host
   drains AutoMobile's pool before it switches provider. Acceptable, or should pools adopt them?
4. **Plan format's home and parser.** #2467 puts the plan format in `sim-core`, which also builds
   for the website's wasm target. Keep it there (with a pure-Rust YAML parser that reports
   positions, chosen against AutoMobile's plan corpus), or put plans in `sim-broker`?
5. **Desktop input.** The desktop drives an unleased device without a lease (today's behavior)
   and takes one only on "Take control". Should any desktop input on a device take a short
   implicit lease, so an agent can't start on a device a person is using?
6. **Retention.** Receipts, journals and plan runs are kept 30 days. AutoMobile pinned exported
   receipts up to 180 days; is 30 enough for simee's users?
