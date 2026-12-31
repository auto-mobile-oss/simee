# Specifications

Formal models of simee's concurrency design, checked with [tlala](https://github.com/tinkworks/tlala),
a TLA+ model checker. They model the design, not the code: a passing check says the design as
written has no counterexample within the bounds below, not that the Rust matches it.

## BrokerLease

`BrokerLease.tla` models one device's lease, device lock, journaled writes and the maintainer's
release, as [docs/design/session-broker.md](../design/session-broker.md) describes them in
"Lease", "Lock order" and "Crash recovery" (#2461, #2462). Part of #2280, tracked in #2792.

What is modeled: clients call in the gate's order (take the device lock, one transaction for the
gate check and the journal intent, the setter, record applied, unlock), acquire a lease, force a
takeover (reverts the old holder's journal under the device lock), and crash (the kernel drops the
lock; a connection lease's holder is gone). Expiry is an event. The maintainer claims a lapsed
lease, reverts its journal under the device lock, frees the lease, and can crash and resume.

Not modeled yet: host-key stacks, the release's reread-and-retry ("Lock order"), several devices,
real time. The conformance test is `crates/sim-core/src/broker/conformance.rs`, a proptest in
`cargo t`. It drives real Rust through random sequences of the spec's actions: `device_lease::Leases`
(acquire, renew, release, the gate's `check`, expiry by clock, a closed connection) and
`recovery::decide` (claim, resume, the resume budget, finish, a live claim left alone), and checks
`NoRevive`, the resume bound and `RevertComplete` after each step. The device lock, the journal,
the device's writes and the store that applies an `Action` are the test's own transcription of the
spec. So findings 1 and 3 (a plain acquire and the release's revert take the device lock, which
lives in `sim-api`'s `device_queue`) and `NoForeignWrite` are not exercised by Rust there; the TLC
configs are their check. It ties the spec to the Rust without proving the code matches the model.

The file-backed table (#3334) needs no change to this model. Each table operation (acquire, renew,
release, force, a gate check) runs under one exclusive file lock after dead processes' connection
leases are dropped, so operations from different processes serialize exactly as the model's atomic
lease transitions do; a holder's process dying is the model's `crash` (its connection lease goes, a
`persist` lease stays to its expiry). What the spec doesn't cover is the file's own failure modes
(an unreadable table, a clock step), which fall back to a per-process table and are tested in
`sim_core::device_lease_store` and `sim_api::lease`.

### Invariants and properties

| Name | Kind | Says |
| --- | --- | --- |
| `RevertComplete` | invariant | a released lease leaves none of its writes on the device |
| `NoForeignWrite` | invariant | no unjournaled write lands on a device someone holds |
| `NoRevive` | action property | a lapsed lease is never revived |
| `EventuallyReleased` | liveness | a lapsed lease is eventually free |
| `ReleasedIfMaintainerRecovers` | liveness | the same, if the maintainer crashes only finitely often |

### Switches

- `AcquireTakesLock`: whether a plain (non-`force`) `device_lease` waits for in-flight calls.
- `RevertTakesLock`: whether the release's revert holds the device lock. The design says it does;
  keep it a named invariant.

### Configs

| Config | Expected |
| --- | --- |
| `BrokerLease.cfg` | safety, design as written: no error |
| `BrokerLeaseLiveness.cfg` | `ReleasedIfMaintainerRecovers`: no error (about 25 s) |
| `BrokerLeaseNoResumeBudget.cfg` | `EventuallyReleased` violated: claim, crash, claim loop (finding 2) |
| `BrokerLeaseAcquireNoLock.cfg` | `NoForeignWrite` violated in 5 states (finding 1) |
| `BrokerLeaseRevertNoLock.cfg` | `RevertComplete` violated in 10 states (finding 3) |

The last three are the seeded design gaps: each must fail, and the failure is the evidence for the
rule in the design doc. Findings 1 and 2 are decided there ("Lock order": a plain acquire takes the
device lock; "Crash recovery": a claimed release is resumed at most 3 times, then the device is
marked dirty and the release finishes). #2461 and the maintainer implement them. The spec doesn't
model the resume budget yet: `BrokerLease.cfg` passes `ReleasedIfMaintainerRecovers` without it.

Bounds: 3 clients, 2 calls each, 3 leases.

## VcpuLifecycle

`VcpuLifecycle.tla` models how one machine's vCPU threads start, stop and are joined (#2286): `spawn_vcpus`, which
every backend's `start_vcpus` goes through, `Cpus::request_stop` with each backend's `force_exit_all`
(`crates/emu-vmm/src/vcpu.rs`, `hv/*.rs`), and the teardown in `machine.rs`.

What is modeled: the starter spawns one thread per vCPU in turn, and a spawn can fail. A thread registers for kicks,
then loops: it checks for the stop, enters the guest, and leaves it when the guest exits (never forced), on a kick,
or on a fault or power-off, which requests the stop itself. The starter waits for a stop, requests it and joins the
threads in order.

Not modeled: threads that wait in the host (a parked or powered-off vCPU, the guest clock's gate, a sleeping guest),
the renderer and device threads, and what a vCPU does in the guest.

| Name | Kind | Says |
| --- | --- | --- |
| `AllJoined` | invariant | when the starter has returned, with or without an error, no vCPU thread is left unjoined |
| `StopTerminates` | liveness | a requested stop ends with every thread joined, even with one blocked in the guest |

| Config | Expected |
| --- | --- |
| `VcpuLifecycle.cfg` | both, for KVM and Hypervisor.framework, whose kick waits for a vCPU's next entry: no error |
| `VcpuLifecycleRepeat.cfg` | both, for WHPX, whose helper kicks until no thread runs: no error |
| `VcpuLifecycleNoCleanup.cfg` | `AllJoined` violated: a failed spawn left the threads before it running. This model found it, and #3857 fixed it |
| `VcpuLifecycleKickOnce.cfg` | `StopTerminates` violated: one kick that doesn't wait misses a thread about to enter the guest |
| `VcpuLifecycleRegisterLate.cfg` | `StopTerminates` violated: a thread that checks for the stop before it registers misses the kick (the rule `Kicks::register` states) |

Bounds: 3 vCPUs.

## ObserveDiff

`ObserveDiff.tla` models the observe/watch diff protocol of [docs/observe.md](../observe.md) ("Applying a diff",
"Watching"; #2286, from #2112): the feed behind `watch` (`FeedState` and `Feed::poll` in
`crates/sim-api/src/observe.rs`) and a client that applies its diffs (`wire::Frame::apply`,
`crates/sim-a11y/src/wire.rs`).

What is modeled: a tree is a map from keys to values and a diff carries the keys that changed, so a diff applied to
the wrong base gives a wrong tree. A cursor is a position in the feed; diffs, resets and UI events each take the
next one. A read that moves only `seq` waits as a carry until the next answer or diff. The feed drops its oldest
diffs, and the reader restarts with `seq` from 1. The client applies every diff after its cursor in order, checks
`epoch` and `base_seq`, and comes back without a cursor when it refuses one.

Not modeled: windows and their hashes (which would catch some wrong trees too), `child_keys` walks, waiting with
`wait_ms`, the end of a feed, and several clients. The reader and the feed's thread are one step: the stream
between them keeps its order.

| Name | Kind | Says |
| --- | --- | --- |
| `ClientCorrect` | invariant | the client's tree is the tree of the frame it names, the one a whole frame gives |
| `NeverRefused` | invariant | the feed never gives a diff its client can't apply |
| `Converges` | liveness | once reads stop, a client that keeps watching reaches the feed's frame |

| Config | Expected |
| --- | --- |
| `ObserveDiff.cfg` | both invariants, the code: no error |
| `ObserveDiffLiveness.cfg` | `Converges`: no error |
| `ObserveDiffSameEpoch.cfg` | both invariants with a restart that keeps the epoch: no error, since a reset puts older cursors out of reach |
| `ObserveDiffResetInReach.cfg` | `NeverRefused` violated: without that, the feed gives a diff of the new history, and the client's epoch check refuses it |
| `ObserveDiffEpochAlone.cfg` | `ClientCorrect` in that same case: no error, the refusal keeps the client right |
| `ObserveDiffNoEpoch.cfg` | `ClientCorrect` violated: without either, the diff applies to the old tree |
| `ObserveDiffCarryLate.cfg` | `NeverRefused` violated: a diff given ahead of the waiting carry leads from a read the client never got |

So two rules keep a client right across a restart, and either is enough: the feed's positions, and the epoch for a
receiver that has only the diffs (a recording, the reader's own stream).

Bounds: 2 keys with 2 values, 5 reads, and one each of restart, dropped diff and UI event.

## Check them

`scripts/check-specs.sh` runs every config above, each against its expected exit code: a passing config passes, a
seeded-gap config must still fail. Name specs to run only those. It uses [tlala](https://github.com/tinkworks/tlala),
a checker that answers as TLC does and needs no Java: `scripts/tlala-fetch.sh` downloads its binary, pinned by version
and SHA-256 (Linux x86_64 and arm64, macOS arm64; elsewhere, build tlala and set `TLALA` to it). CI runs it on every
change, in the `repo` lane of `scripts/ci/checks.sh` (`ci.yml`'s `checks` job, or `checks-host` when mek answers
`checks`), so `ci-ok` waits for it.

By hand, each check is one command (`--no-deadlock` because the bounds make terminal states expected):

```bash
"$(scripts/tlala-fetch.sh)" check docs/specs/BrokerLease.tla --config docs/specs/BrokerLease.cfg --no-deadlock
```

Last run (`scripts/check-specs.sh`, tlala 0.1.7, a shared Apple M3 Max, 2026-12-31): every config gave its expected
result, about 3 s in all. `BrokerLease.cfg` found 556,474 distinct states (TLC's count), `VcpuLifecycle.cfg` 1,321 and `ObserveDiff.cfg` 817,512.
