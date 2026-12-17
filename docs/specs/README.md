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

`scripts/check-broker-lease.sh` runs every config above, each against its expected exit code (a
passing config passes; a seeded-gap config must still fail), about 45 s; `--quick` skips the
liveness run. It needs a JDK 11 or newer on PATH and fetches TLC through `scripts/tlc-fetch.sh`,
which pins `tla2tools.jar` to TLC v1.8.0 and checks its SHA-256 on every run (set `TLA2TOOLS` to
use another jar; the older 1.7.4 and 2.19 jars don't know `-noGenerateSpecTE`). No PR workflow runs
it: it is a local check when the spec or the broker design changes.

By hand, each check is one command (`-deadlock` because the call bounds make terminal states
expected; `-noGenerateSpecTE` stops TLC writing `*_TTrace_*` files when a check fails, as the three
seeded configs do; `-metadir` keeps its state files out of the tree):

```bash
cd docs/specs
java -XX:+UseParallelGC -cp "$(../../scripts/tlc-fetch.sh)" tlc2.TLC -deadlock -noGenerateSpecTE \
  -workers auto -metadir /tmp/tlc -config BrokerLease.cfg BrokerLease.tla
```

Bounds: 3 clients, 2 calls each, 3 leases.

Last run (TLC 2026.12.06 (rev ee917f6), JRE 21, 4.5 MB jar, Linux x86_64, `-workers auto`, 2026-12-09):
safety config 1,453,372 states generated (556,474 distinct), depth 37, no error, about 6 s;
liveness config the same state count, no error, about 26 s.

Last run of `scripts/check-broker-lease.sh` (TLC v1.8.0, JRE 11, Linux, 2026-12-15): every config gave its
expected result, 44 s in all.
