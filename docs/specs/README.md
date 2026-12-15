# Specifications

Formal models of simee's concurrency design, checked with [TLC](https://github.com/tlaplus/tlaplus),
the TLA+ model checker. They model the design, not the code: a passing check says the design as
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

### Check it

Needs a JDK (11 or newer) and `tla2tools.jar` from the
[TLA+ releases](https://github.com/tlaplus/tlaplus/releases). `-deadlock` is needed because the
call bounds make terminal states expected; `-noGenerateSpecTE` stops TLC writing `*_TTrace_*` trace files when a check fails (the three seeded configs do), and `-metadir` keeps its state files out of the tree.

```bash
cd docs/specs
java -XX:+UseParallelGC -cp tla2tools.jar tlc2.TLC -deadlock -noGenerateSpecTE -workers auto \
  -metadir /tmp/tlc -config BrokerLease.cfg BrokerLease.tla
```

Bounds: 3 clients, 2 calls each, 3 leases.

Last run (TLC 2026.12.06 (rev ee917f6), JRE 21, 4.5 MB jar, Linux x86_64, `-workers auto`, 2026-12-09):
safety config 1,453,372 states generated (556,474 distinct), depth 37, no error, about 6 s;
liveness config the same state count, no error, about 26 s.

## VcpuLifecycle

`VcpuLifecycle.tla` models starting, stopping and joining one machine's vCPU threads: `start_vcpus`
(`crates/emu-vmm/src/hv/{kvm,hvf,whpx}.rs`), `Cpus::request_stop` and `force_exit_all`
(`vcpu.rs`, the kvm `vcpu-kick` helper) and `boot_and_run`'s teardown (`machine.rs`). Part of #2286.

What is modeled: the starter spawns one thread per vCPU in turn, and a spawn can fail. Each thread
checks `stopping`, enters the guest and leaves it on a guest exit (the guest's choice, never forced),
on a kick, or on a fault that requests the stop. A kick reaches only a thread in the guest. The
starter waits for a stop, requests it, and joins each thread in order.

Not modeled: PSCI power states, the guest clock's gate and the wakers (the HVF and WHPX kick
paths), what a vCPU does inside the guest. The model assumes a kick aimed at a thread between its
`is_stopping` check and its guest entry is lost; that is true of a signal-based kick, and the
modeled helper thread is what the KVM backend does about it. A backend whose kick sticks (HVF's
`hv_vcpus_exit` before a run) needs no helper.

| Name | Kind | Says |
| --- | --- | --- |
| `AllJoined` | invariant | when the starter has returned, Ok or Err, no vCPU thread is left unjoined |
| `StopTerminates` | liveness | a requested stop ends with every thread joined, even with one blocked in the guest |

| Config | Expected |
| --- | --- |
| `VcpuLifecycle.cfg` | `AllJoined`, design with cleanup and a repeating kick: no error (553 states, about 1 s) |
| `VcpuLifecycleLiveness.cfg` | `StopTerminates`: no error |
| `VcpuLifecycleNoCleanup.cfg` | `AllJoined` violated: the code as it is |
| `VcpuLifecycleKickOnce.cfg` | `StopTerminates` violated: a thread enters the guest after the single kick and blocks |

**Finding.** `VcpuLifecycleNoCleanup.cfg` is the start path as written. The KVM and HVF
`start_vcpus` spawn in a loop with `?` (kvm.rs) or `collect::<io::Result<_>>()` (hvf.rs): when
spawning vCPU k fails, the k-1 threads already started keep their handles in a vector that is
dropped, so they are detached and nothing requests a stop for them. They run on with the VM's
`Cpus` alive, and `boot_and_run` returns the error without joining. The fix the model passes
(`CleanupOnSpawnFail = TRUE`): on a failed spawn, `request_stop` and join the started threads
before returning the error. Not yet fixed in the code; see #2286.

## ObserveDiff

`ObserveDiff.tla` models the observe/watch diff protocol of [docs/observe.md](../observe.md)
("Applying a diff", "Watching"): a reader makes frames, the feed keeps their diffs after a cursor,
and a client applies diffs from `base_seq` or starts again from a whole frame. Code:
`wire::Frame::diff` and `wire::Frame::apply` in `crates/sim-a11y/src/wire.rs`, and the feed behind
`watch` in `crates/sim-api/src/observe`. Part of #2286, from #2112.

What is modeled: a tree is a map from keys to values and a diff carries the keys that changed, so a
diff applied to the wrong base gives a tree no frame holds. The feed sends a diff only when the
frame changed, bounds its log (it drops the oldest), and answers a whole frame (`reset`) for a
cursor it no longer holds. The reader restarts: `seq` starts over, and a new epoch tells the
histories apart.

Not modeled: windows and the window hash, `child_keys` walks, UI events, `wait_ms`, several clients
on one feed, and the answer carrying a list of diffs (the model answers one per call; the client
applies them in order, so the steps are the same).

| Name | Kind | Says |
| --- | --- | --- |
| `ClientCorrect` | invariant | the client's tree is the tree of the frame it names, the one a full snapshot gives |
| `Converges` | liveness | once reads stop, a client that keeps watching reaches the feed's last frame |

| Config | Expected |
| --- | --- |
| `ObserveDiff.cfg` | `ClientCorrect`, the protocol as documented: no error (2.7 million states, about 12 s) |
| `ObserveDiffLiveness.cfg` | `Converges`: no error (about 40 s) |
| `ObserveDiffNoEpoch.cfg` | `ClientCorrect` violated: a restart that keeps the epoch lets a diff of the new history apply to the old tree |

The last config is why the epoch is in the frame and in the cursor: `seq` alone restarts, so
`base_seq` can name two different reads.

## Run them all

`scripts/check-specs.sh` runs every config above, each against its expected exit code (a passing
config passes; a seeded-gap config must still fail), about two minutes. `--quick` skips the slow
liveness runs. Set `TLA2TOOLS` to the jar (v1.8.0 or later; the older 1.7.4 and 2.19 jars don't
know `-noGenerateSpecTE`). No workflow runs it yet: editing `.github/workflows` is outside #2286's
first slice, so a CI job (budget: under 3 minutes on a hosted runner, JDK 21, a pinned jar with its
SHA-256) is left to a follow-up.

Last run (TLC 2026.12.11 (rev 308bdb6), JRE 21, Linux x86_64, 4 cores, 2026-12-12): every config
above gave its expected result; the whole script took 1 m 52 s.
